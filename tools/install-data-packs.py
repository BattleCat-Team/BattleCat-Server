"""Install data packs from the published releases named in data/data-packs.json.

Headless equivalent of the panel's Data packs page (server/panel/src/datapacks.rs):
each build version's release ``<appBuildId>-v<version>`` carries its manifest and every
map file once, as ``<sha256>.z`` (zlib). Installing fetches only the files the build
lacks, copies those another installed build already has, verifies each file against
the manifest, and records the pack in ``data/packs/<build folder>.json``.
"""
import argparse
import hashlib
import json
import sys
import urllib.error
import urllib.request
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MAX_LISTING_BYTES = 4 << 20
MAX_MANIFEST_BYTES = 1 << 20
MAX_FILE_BYTES = 1 << 30
MAX_FILES = 4096
USER_AGENT = 'BattleCatDataPacks'


def tag(name):
    """`main_1963-v2` -> ("main_1963", 2)."""
    build, separator, version = name.rpartition('-v')
    if not separator or not build or not all(c.islower() or c.isdigit() or c == '_' for c in build):
        return None
    try:
        version = int(version)
    except ValueError:
        return None
    return (build, version) if version >= 1 else None


def map_file(name):
    """`collision/<map>.bccol` or `navigation/<map>.bcnav`."""
    kind, slash, file = name.partition('/')
    extension = {'collision': '.bccol', 'navigation': '.bcnav'}.get(kind)
    if not slash or not extension:
        return False
    stem = file[:-len(extension)] if file.endswith(extension) else ''
    return bool(stem) and all(c.islower() or c.isdigit() or c in '-_' for c in stem)


def _digest(value):
    return len(value) == 64 and all(c.isdigit() or 'a' <= c <= 'f' for c in value)


def validate(manifest, build, version):
    """A downloaded manifest must name its release and only map data, held in valid releases."""
    if not isinstance(manifest, dict) or manifest.get('build') != build or manifest.get('version') != version:
        raise ValueError('the pack manifest names another release')
    files = manifest.get('files')
    if not isinstance(files, dict) or not files or len(files) > MAX_FILES:
        raise ValueError('the pack manifest lists no or too many files')
    for name, file in files.items():
        if not map_file(name) or not isinstance(file, dict):
            raise ValueError(f'the pack manifest names an invalid file: {name}')
        if not _digest(file.get('sha256', '')) or not all(
                isinstance(file.get(key), int) and 0 <= file[key] <= MAX_FILE_BYTES
                for key in ('size', 'packed')) or tag(str(file.get('release', ''))) is None:
            raise ValueError(f'the pack manifest names an invalid file: {name}')


def record_path(data, folder):
    return data / 'packs' / f'{folder}.json'


def stored_path(data, folder, name):
    kind, file = name.split('/', 1)
    return data / kind / folder / file


def installed_record(data, folder):
    path = record_path(data, folder)
    if not path.is_file():
        return None
    try:
        pack = json.loads(path.read_text(encoding='utf-8'))
    except ValueError:
        return None
    return pack if isinstance(pack, dict) and isinstance(pack.get('files'), dict) else None


def _sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def intact(data, folder, build):
    """The installed pack of a build folder and whether its files are still as installed for `build`."""
    pack = installed_record(data, folder)
    if pack is None:
        return None
    complete = pack.get('build') == build and all(map_file(name)
                   and (stored_path(data, folder, name)).is_file()
                   and _sha256(stored_path(data, folder, name)) == sha256
                   for name, sha256 in pack['files'].items())
    return pack, complete


def plan(data, folder, manifest):
    """Files the build folder does not hold yet: a copy with the same digest from any installed
    pack, or None to fetch."""
    copies = {}
    packs = data / 'packs'
    if packs.is_dir():
        for entry in packs.iterdir():
            pack = installed_record(data, entry.stem)
            if pack:
                for name, sha256 in pack['files'].items():
                    if map_file(name):
                        copies.setdefault(sha256, stored_path(data, entry.stem, name))
    return [(name, copies.get(file['sha256']))
            for name, file in manifest['files'].items()
            if not (stored_path(data, folder, name)).is_file()
            or _sha256(stored_path(data, folder, name)) != file['sha256']]


def _write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)


def apply(data, folder, manifest, fetch):
    """Prepare every planned file next to its place, then replace the installed pack. The build
    stays unserved while its record is missing (data-packs.cjs checks it)."""
    previous = installed_record(data, folder)
    prepared = []
    try:
        for name, source in plan(data, folder, manifest):
            file = manifest['files'][name]
            target = stored_path(data, folder, name)
            partial = target.with_suffix('.partial')
            copied = source.read_bytes() if source and source.is_file() else None
            if copied is None or _sha256_bytes(copied) != file['sha256']:
                copied = fetch(name, file)
            if _sha256_bytes(copied) != file['sha256']:
                raise ValueError(f'{name} differs from its manifest')
            _write(partial, copied)
            prepared.append((partial, target))
    except Exception:
        for partial, _ in prepared:
            partial.unlink(missing_ok=True)
        raise
    record = record_path(data, folder)
    record.unlink(missing_ok=True)
    for partial, target in prepared:
        partial.replace(target)
    if previous:
        for name in previous['files']:
            if map_file(name) and name not in manifest['files']:
                stored_path(data, folder, name).unlink(missing_ok=True)
    pack = {'build': manifest['build'], 'version': manifest['version'],
            'files': {name: manifest['files'][name]['sha256'] for name in sorted(manifest['files'])}}
    _write(record, (json.dumps(pack, indent=2) + '\n').encode('utf-8'))


def _sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def _get(url, limit):
    request = urllib.request.Request(url, headers={'User-Agent': USER_AGENT})
    try:
        with urllib.request.urlopen(request) as response:
            data = response.read(limit + 1)
    except (urllib.error.URLError, TimeoutError) as error:
        raise ValueError(f'{url}: {error}') from error
    if len(data) > limit:
        raise ValueError(f'{url} is larger than expected')
    return data


def releases(repository):
    """The newest release of each client build: {appBuildId: (version, manifest URL)}."""
    listing = json.loads(_get(f'https://api.github.com/repos/{repository}/releases?per_page=100',
                               MAX_LISTING_BYTES))
    newest = {}
    if not isinstance(listing, list):
        return newest
    for release in listing:
        if release.get('draft') or release.get('prerelease'):
            continue
        parsed = tag(str(release.get('tag_name', '')))
        if not parsed:
            continue
        build, version = parsed
        manifest = next((asset.get('browser_download_url') for asset in release.get('assets', [])
                         if asset.get('name') == f'{release["tag_name"]}.json'), None)
        if manifest and (build not in newest or newest[build][0] < version):
            newest[build] = (version, manifest)
    return newest


def published(release, build):
    """A build version's manifest, downloaded and validated against its release."""
    version, url = release
    manifest = json.loads(_get(url, MAX_MANIFEST_BYTES))
    validate(manifest, build, version)
    return manifest


def fetch_object(repository, name, file):
    """A compressed object, inflated to its published size."""
    url = f"https://github.com/{repository}/releases/download/{file['release']}/{file['sha256']}.z"
    packed = _get(url, file['packed'])
    if len(packed) != file['packed']:
        raise ValueError(f"{url} is not {file['packed']} bytes")
    data = zlib.decompressobj().decompress(packed, file['size'] + 1)
    if len(data) != file['size']:
        raise ValueError(f"{url} does not inflate to {file['size']} bytes")
    return data


def builds(data):
    """{build folder: appBuildId} from data/builds/*/build.json."""
    result = {}
    for profile in sorted((data / 'builds').glob('*/build.json')):
        result[profile.parent.name] = json.loads(profile.read_text(encoding='utf-8'))['appBuildId']
    return result


def install(data, folder, build, release, repository):
    """Installs the newest pack of one build; returns the installed version."""
    manifest = published(release, build)
    current = intact(data, folder, build)
    if current and current[1] and current[0].get('version') == manifest['version']:
        print(f'{folder}: data pack v{manifest["version"]} is already installed')
        return manifest['version']
    received = [0]

    def fetch(name, file):
        data = fetch_object(repository, name, file)
        received[0] += file['packed']
        print(f'{folder}: {name} ({received[0]} bytes fetched)', flush=True)
        return data

    apply(data, folder, manifest, fetch)
    print(f'{folder}: installed data pack v{manifest["version"]}')
    return manifest['version']


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('builds', nargs='*', help='build folders (season2, season3) or appBuildIds '
                        '(s02_65, main_1963); default: all')
    parser.add_argument('--data-dir', type=Path, default=ROOT / 'data')
    parser.add_argument('--repository', help='data repository owner/name (default: data/data-packs.json)')
    args = parser.parse_args(argv)
    data = args.data_dir.resolve()
    repository = args.repository or json.loads(
        (data / 'data-packs.json').read_text(encoding='utf-8'))['repository']
    known = builds(data)
    by_build = {build: folder for folder, build in known.items()}
    requested = [token for name in args.builds for token in name.split(',') if token]
    folders = sorted(known) if not requested or requested == ['all'] else [
        by_build.get(token, token) for token in requested]
    for folder in folders:
        if folder not in known:
            parser.error(f'unknown build {folder}; known builds: {", ".join(sorted(known))}')
    available = releases(repository)
    for folder in folders:
        build = known[folder]
        if build not in available:
            raise ValueError(f'no published data pack for {build} in {repository}')
        install(data, folder, build, available[build], repository)
    return 0


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (OSError, ValueError, KeyError) as error:
        print(f'ERROR: {error}', file=sys.stderr)
        sys.exit(1)
