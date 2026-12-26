#!/usr/bin/env python3
"""Backs up the data of a Docker BattleCat server that cannot be recreated, without stopping it.

One archive holds the account database (accounts, progression, stats, friends, parties, loadouts, challenges), the
federation database, the shared MongoDB progression and the server's own configuration. The databases are copied with
their online backup interfaces, so the copies are consistent while players are connected. An archive only gets its
final name after every part was checked.
"""
import datetime
import grp
import hashlib
import json
import os
import pathlib
import shutil
import sqlite3
import subprocess
import sys
import tarfile
import tempfile

env = os.environ.get
SERVER = pathlib.Path(env('BATTLECAT_DIR', '/home/cyber/battlecat'))
VOLUME = env('BATTLECAT_VOLUME', 'battlecat_battlecat_data')
MONGO = env('BATTLECAT_MONGO', 'battlecat-mongo')  # Empty without MongoDB.
MONGO_DATABASE = env('BATTLECAT_MONGO_DATABASE', 'battlecat')
TARGET = pathlib.Path(env('BATTLECAT_BACKUP_DIR', '/var/backups/battlecat'))
GROUP = env('BATTLECAT_BACKUP_GROUP', 'battlecat')  # May read the archives; they hold password hashes and keys.
KEEP_ALL_DAYS = int(env('BATTLECAT_KEEP_ALL_DAYS', '7'))
KEEP_DAILY_DAYS = int(env('BATTLECAT_KEEP_DAILY_DAYS', '60'))
MINIMUM_FREE = 5 * 1024 ** 3
DATABASES = ['accounts.sqlite', 'federation.sqlite']
CONFIGURATION = ['.env', 'docker-compose.yml', 'server/server.ini', 'server/config.cjs', 'server/certs']
PREFIX, SUFFIX, STAMP = 'battlecat-', '.tar.gz', '%Y-%m-%dT%H%M%SZ'


def run(*command, **options):
    result = subprocess.run(command, stderr=subprocess.PIPE, **options)
    if result.returncode:
        raise RuntimeError(f'{command[0]} {command[1]} failed: {result.stderr.decode(errors="replace").strip()[-500:]}')
    return result


def copy_sqlite(source, copy):
    """Copies a database that is in use and returns its row count per table."""
    live = sqlite3.connect(f'file:{source}?mode=ro', uri=True, timeout=30)
    saved = sqlite3.connect(copy)
    try:
        live.backup(saved)
        saved.execute('PRAGMA journal_mode=DELETE')  # One file, without a -wal beside it.
        check = saved.execute('PRAGMA integrity_check').fetchall()
        if check != [('ok',)]:
            raise RuntimeError(f'{source.name}: integrity check failed: {check[:3]}')
        tables = [name for name, in saved.execute(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")]
        return {name: saved.execute(f'SELECT COUNT(*) FROM "{name}"').fetchone()[0] for name in tables}
    finally:
        saved.close()
        live.close()


def copy_mongo(copy):
    with open(copy, 'wb') as file:
        run('docker', 'exec', MONGO, 'mongodump', '--quiet', '--archive', '--db', MONGO_DATABASE, stdout=file)
    if copy.stat().st_size == 0:
        raise RuntimeError('mongodump wrote nothing')
    with open(copy, 'rb') as file:  # Reads the whole archive and imports nothing.
        run('docker', 'exec', '-i', MONGO, 'mongorestore', '--archive', '--dryRun', stdin=file, stdout=subprocess.DEVNULL)


def digest(path):
    with open(path, 'rb') as file:
        return hashlib.file_digest(file, 'sha256').hexdigest()


def expired(names, now):
    """The archives to remove: all of the last days stay, then the newest of each day, then none."""
    remove, days = [], set()
    for name in sorted(names, reverse=True):
        try:
            made = datetime.datetime.strptime(name, PREFIX + STAMP + SUFFIX).replace(tzinfo=datetime.timezone.utc)
        except ValueError:
            continue  # Not one of these archives.
        age = now - made
        newest = made.date() not in days
        days.add(made.date())
        if age > datetime.timedelta(days=KEEP_DAILY_DAYS) or (age > datetime.timedelta(days=KEEP_ALL_DAYS) and not newest):
            remove.append(name)
    return remove


def main():
    now = datetime.datetime.now(datetime.timezone.utc)
    os.umask(0o022)
    TARGET.parent.mkdir(parents=True, exist_ok=True)  # The group must be able to pass through it.
    os.umask(0o077)
    TARGET.mkdir(exist_ok=True)
    group = grp.getgrnam(GROUP).gr_gid
    os.chown(TARGET, 0, group)
    TARGET.chmod(0o750)
    if shutil.disk_usage(TARGET).free < MINIMUM_FREE:
        raise RuntimeError(f'less than {MINIMUM_FREE >> 30} GiB free on {TARGET}')
    data = pathlib.Path(run('docker', 'volume', 'inspect', VOLUME, '--format', '{{.Mountpoint}}',
                            stdout=subprocess.PIPE).stdout.decode().strip())
    final = TARGET / now.strftime(PREFIX + STAMP + SUFFIX)
    with tempfile.TemporaryDirectory(prefix='.partial-', dir=TARGET) as work:
        work = pathlib.Path(work)
        content = work / final.name.removesuffix(SUFFIX)
        content.mkdir()
        manifest = {'created': now.isoformat(timespec='seconds'), 'tables': {}, 'missing': [], 'sha256': {}}
        for name in DATABASES:
            manifest['tables'][name] = copy_sqlite(data / name, content / name)
        if MONGO:
            copy_mongo(content / 'mongo.archive')
        for name in CONFIGURATION:
            source, copy = SERVER / name, content / 'config' / name
            copy.parent.mkdir(parents=True, exist_ok=True)
            if source.is_dir():
                shutil.copytree(source, copy)
            elif source.exists():
                shutil.copy2(source, copy)
            else:
                manifest['missing'].append(name)
        for path in sorted(content.rglob('*')):
            if path.is_file():
                manifest['sha256'][path.relative_to(content).as_posix()] = digest(path)
        (content / 'manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')
        archive = work / final.name
        with tarfile.open(archive, 'w:gz') as tar:
            tar.add(content, content.name)
        with tarfile.open(archive) as tar:  # Reads every byte back.
            for name, expected in manifest['sha256'].items():
                if hashlib.file_digest(tar.extractfile(f'{content.name}/{name}'), 'sha256').hexdigest() != expected:
                    raise RuntimeError(f'{name} differs in the archive')
        with open(archive, 'rb') as file:
            os.fsync(file.fileno())
        os.chown(archive, 0, group)
        archive.chmod(0o640)
        archive.rename(final)
    removed = expired([path.name for path in TARGET.iterdir()], now)
    for name in removed:
        (TARGET / name).unlink()
    accounts = manifest['tables']['accounts.sqlite']
    print(f'{final}: {final.stat().st_size / 1024 ** 2:.1f} MiB, {sum(accounts.values())} account rows in {len(accounts)} tables, '
          f'{len(removed)} old removed' + (f', missing {manifest["missing"]}' if manifest['missing'] else ''))


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        sys.exit(f'Backup failed: {error}')
