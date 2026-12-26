"""Packages output/server, the server as it is shipped, from this repository's build (Build.bat).
The tools repository packages the server with stage_server and publish as well.

Usage: python tools/package_server.py [--mode insecure|own-ca]
"""
import argparse
import hashlib
import errno
import json
import re
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SERVER_CERTIFICATES = {
    'own-ca': ('probe-ca.pem', 'probe-server.pem', 'probe-server-key.pem',
               'proxy-server.pem', 'proxy-server-key.pem', 'ca-bundle.pem'),
    # insecure ships only the self-signed server certs: no CA, no client trust bundle.
    'insecure': ('probe-server.pem', 'probe-server-key.pem', 'proxy-server.pem', 'proxy-server-key.pem'),
}
# The formats the game server reads (game/collision.rs, game/navigation.rs).
MAGIC = {'.bccol': b'BCCOL2\0\0', '.bcnav': b'BCNAV2\0\0'}


def map_files(data: Path, folder: str) -> list[str]:
    """The build's baked map data as `<kind>/<file>`, stored at data/<kind>/<folder>/<file>."""
    files = [*(data / 'collision' / folder).glob('*.bccol'), *(data / 'navigation' / folder).glob('*.bcnav')]
    for path in files:
        with path.open('rb') as file:
            if file.read(8) != MAGIC[path.suffix]:
                raise ValueError(f'{path} is not in the format the game server reads; rebake it or copy the '
                                 'installed data pack files from output/server/data into data/')
    return sorted(f'{path.parent.parent.name}/{path.name}' for path in files)


def stored(data: Path, folder: str, name: str) -> Path:
    kind, file = name.split('/')
    return data / kind / folder / file


LEGACY_MARKER = 'revival-package.json'

def news_configuration(filename):
    original = filename.read_bytes()
    data = json.loads(original)
    changed = False
    for item in data['news']:
        if 'placements' not in item:
            # Before configurable placements, every entry appeared in the Main menu feed.
            item['placements'] = ['Main menu']
            changed = True
    return (json.dumps(data, indent=2, ensure_ascii=False) + '\n').encode('utf-8') if changed else original

def manifest(directory, kind):
    files = {p.relative_to(directory).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
             for p in sorted(directory.rglob('*')) if p.is_file()}
    return {'package': f'BattleCat-{kind}', 'configuration': 'Release', 'files': files}

def inside(directory, relative):
    """Check every destination, including existing junctions, before writing/removing."""
    destination = (directory / relative).resolve()
    destination.relative_to(directory.resolve())
    if destination == directory.resolve():
        raise ValueError('Refusing to replace the package root as a file')
    return destination

def metadata_path(root, kind):
    if kind not in ('client', 'server'):
        raise ValueError(f'Unknown package: {kind}')
    return inside(root, f'build/package-manifests/{kind}.json')


def previous_files(directory, kind, metadata):
    if not directory.exists():
        return set()
    legacy = inside(directory, LEGACY_MARKER)
    marker = metadata if metadata.is_file() else legacy
    if not marker.is_file():
        raise FileExistsError(f'{directory} is not a generated package; move it aside first')
    data = json.loads(marker.read_text(encoding='utf-8'))
    if data.get('package') not in (f'BattleCat-{kind}', f'XDefiantRevival-{kind}'):
        raise ValueError(f'Wrong package marker: {marker}')
    files = set(data['files'])
    if legacy.is_file():
        files.add(LEGACY_MARKER)
    for relative in files:
        inside(directory, relative)
    return files

def publish(staged, destination, kind, metadata):
    old = previous_files(destination, kind, metadata)
    new = {p.relative_to(staged).as_posix() for p in staged.rglob('*') if p.is_file()}
    destination.mkdir(parents=True, exist_ok=True)
    # Delete only manifest-owned files; preserve unknown files and server state.
    obsolete = old - new - {LEGACY_MARKER}
    for relative in obsolete:
        inside(destination, relative).unlink(missing_ok=True)
    for relative in sorted(new):
        target = inside(destination, relative)
        target.parent.mkdir(parents=True, exist_ok=True)
        if target.is_file() and target.read_bytes() == (staged / relative).read_bytes():
            continue
        temporary = inside(destination, relative + '.battlecat-tmp')
        shutil.copyfile(staged / relative, temporary)
        temporary.replace(target)
    metadata.parent.mkdir(parents=True, exist_ok=True)
    temporary = inside(metadata.parent, metadata.name + '.tmp')
    temporary.write_text(json.dumps(manifest(staged, kind), indent=2) + '\n', encoding='utf-8')
    temporary.replace(metadata)
    if LEGACY_MARKER in old:
        inside(destination, LEGACY_MARKER).unlink(missing_ok=True)
    parents = {parent for relative in obsolete for parent in Path(relative).parents if parent != Path('.')}
    for parent in sorted(parents, key=lambda p: len(p.parts), reverse=True):
        try:
            directory = inside(destination, parent)
            if any(directory.iterdir()):
                continue
            directory.rmdir()
        except FileNotFoundError:
            pass
        except OSError as error:
            if error.errno not in (errno.ENOTEMPTY, errno.EEXIST):
                raise


def copy(source, directory, relative):
    if not source.is_file():
        raise FileNotFoundError(f'Required runtime file missing: {source}')
    target = inside(directory, relative)
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, target)


def stage_server(server: Path, server_repo: Path, output: Path, mode: str):
    """Fills the staged folder `server` from the built repository; `output` holds the previous package,
    whose server.ini, news and news images are kept."""
    if mode not in SERVER_CERTIFICATES:
        raise ValueError(f'Unknown TLS mode: {mode}')
    notices = {'server': (server_repo / 'THIRD-PARTY-NOTICES.txt').read_text(encoding='utf-8')}
    if not notices['server'].strip():
        raise ValueError(f'{server_repo / "THIRD-PARTY-NOTICES.txt"} is empty')
    copy(server_repo / 'build/cargo/release/battlecat-gameserver.exe', server, 'bin/battlecat-gameserver.exe')
    copy(server_repo / 'build/cargo/release/battlecat-panel.exe', server, 'BattleCatPanel.exe')
    # Build profiles, game content and the event layouts the panel shows; Build.bat replaces
    # them with the repository's.
    for file in sorted([*(server_repo / 'data').rglob('*.json'), *(server_repo / 'data/builds').glob('*/event-schemas.txt')]):
        copy(file, server, 'data/' + file.relative_to(server_repo / 'data').as_posix())
    # Map data baked from the maintainer's game files is installed as a local pack (version 0);
    # elsewhere the panel installs each build's published pack. A pack the panel installed over
    # identical files keeps its published version.
    for folder in sorted(path.name for path in (server_repo / 'data/builds').iterdir() if path.is_dir()):
        names = map_files(server_repo / 'data', folder)
        if not names:
            continue
        for name in names:
            source = stored(server_repo / 'data', folder, name)
            copy(source, server, 'data/' + source.relative_to(server_repo / 'data').as_posix())
        build = json.loads((server_repo / 'data/builds' / folder / 'build.json').read_text(encoding='utf-8'))['appBuildId']
        pack = {'build': build, 'version': 0,
                'files': {name: hashlib.sha256(stored(server_repo / 'data', folder, name).read_bytes()).hexdigest() for name in names}}
        existing_pack = inside(output, f'server/data/packs/{folder}.json')
        if existing_pack.is_file():
            installed = json.loads(existing_pack.read_text(encoding='utf-8'))
            if (installed['build'], installed['files']) == (build, pack['files']):
                pack['version'] = installed['version']
        target = inside(server, f'data/packs/{folder}.json')
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(json.dumps(pack, indent=2) + '\n', encoding='utf-8')
    copy(server_repo / 'server/config.cjs', server, 'config.cjs')
    copy(server_repo / 'server/data-packs.cjs', server, 'data-packs.cjs')
    existing_settings = inside(output, 'server/server.ini')
    server_settings = (existing_settings if existing_settings.is_file() else server_repo / 'server/server.ini').read_text(encoding='utf-8-sig')
    server_settings = re.sub(r'(?im)^(Name[ \t]*=[ \t]*)XDefiant Revival[ \t]*$', r'\1BattleCat', server_settings)
    (server / 'server.ini').write_text(server_settings, encoding='utf-8')
    copy(server_repo / 'server/start_services.cjs', server, 'internal/supervisor.cjs')
    copy(server_repo / 'server/prepare-services.cjs', server, 'internal/prepare-services.cjs')
    copy(server_repo / 'server/start_services.bat', server, 'Start-Server.bat')
    for component in ('backend', 'proxy'):
        for name in ('package.json', 'package-lock.json'):
            source = server_repo / 'server' / component / name
            if name == 'package.json' or source.is_file():
                copy(source, server, f'{component}/{name}')
        for folder in ('src', 'config'):
            source = server_repo / 'server' / component / folder
            if source.is_dir():
                for file in sorted(source.rglob('*')):
                    if file.is_file() and file.suffix in ('.js', '.cjs', '.json'):
                        relative = f'{component}/{folder}/{file.relative_to(source).as_posix()}'
                        existing_news = inside(output, 'server/' + relative)
                        if relative == 'backend/config/news.json' and existing_news.is_file():
                            target = inside(server, relative)
                            target.parent.mkdir(parents=True, exist_ok=True)
                            target.write_bytes(news_configuration(existing_news))
                        else:
                            copy(file, server, relative)
    # Stamp the commit the server is built from, for the in-game overlay's version line.
    try:
        commit = subprocess.check_output(['git', 'rev-parse', '--short', 'HEAD'], cwd=server_repo, text=True).strip()
        dirty = subprocess.check_output(['git', 'status', '--porcelain'], cwd=server_repo, text=True).strip()
        stamp = inside(server, 'backend/build-commit.txt')
        stamp.parent.mkdir(parents=True, exist_ok=True)
        stamp.write_text(commit + ('-dirty' if dirty else ''), encoding='utf-8')
    except (OSError, subprocess.CalledProcessError):
        pass
    news_assets = server_repo / 'server/backend/assets/news'
    if news_assets.is_dir():
        for file in sorted(news_assets.iterdir()):
            if file.is_file() and file.suffix.lower() in ('.png', '.jpg', '.jpeg'):
                relative = 'backend/assets/news/' + file.name
                existing_image = inside(output, 'server/' + relative)
                copy(existing_image if existing_image.is_file() else file, server, relative)
    item_images = server_repo / 'server/backend/assets/items'
    if item_images.is_dir():
        for file in sorted(item_images.glob('*.png')):
            copy(file, server, 'backend/assets/items/' + file.name)
    for name in SERVER_CERTIFICATES[mode]:
        copy(server_repo / 'server/certs' / name, server, 'certs/' + name)
    for name in ('LICENSE-MIT', 'LICENSE-APACHE'):
        copy(server_repo / 'server/gameserver/vendor/quinn-proto' / name, server, 'internal/licenses/quinn-proto/' + name)
    (server / 'internal/licenses/THIRD_PARTY.txt').write_text(notices['server'].strip() + '\n', encoding='utf-8')


def package_server(root: Path = ROOT, mode: str = 'insecure', server_repo: Path | None = None):
    """Packages root/output/server from the built server repository (root itself by default)."""
    root = root.resolve()
    server_repo = (server_repo or root).resolve()
    output = inside(root, 'output')
    metadata = metadata_path(root, 'server')
    previous_files(inside(output, 'server'), 'server', metadata)
    output.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='.package-', dir=output) as temporary:
        server = Path(temporary).resolve() / 'server'
        server.mkdir()
        stage_server(server, server_repo, output, mode)
        publish(server, inside(output, 'server'), 'server', metadata)
    print(f'Ready server: {output / "server"}')


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('--mode', choices=sorted(SERVER_CERTIFICATES), default='insecure')
    package_server(mode=parser.parse_args().mode)


if __name__ == '__main__':
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f'ERROR: {error}', file=sys.stderr)
        sys.exit(1)
