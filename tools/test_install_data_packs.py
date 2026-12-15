import hashlib
import importlib.util
import tempfile
import unittest
import zlib
from pathlib import Path

SOURCE = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('install_data_packs', SOURCE / 'tools/install-data-packs.py')
installer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(installer)


def published(release, data):
    return {'sha256': hashlib.sha256(data).hexdigest(), 'size': len(data),
            'packed': len(zlib.compress(data)), 'release': release}


def manifest(version, files):
    return {'build': 'main_1963', 'version': version,
            'files': {name: published('main_1963-v1', data) for name, data in files}}


def install_from(data, folder, pack, server):
    fetched = []

    def fetch(name, file):
        fetched.append(name)
        return dict(server)[name]

    installer.apply(data, folder, pack, fetch)
    return fetched


class InstallerTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.data = Path(self.temporary.name)

    def test_an_update_fetches_only_changed_files_and_removes_those_the_build_no_longer_has(self):
        first = [('collision/arena.bccol', b'arena'), ('navigation/arena.bcnav', b'route')]
        self.assertEqual(len(install_from(self.data, 'season3', manifest(1, first), first)), 2)
        self.assertEqual(installer.intact(self.data, 'season3', 'main_1963')[0]['version'], 1)
        second = [('collision/arena.bccol', b'arena'), ('collision/mayday.bccol', b'mayday')]
        self.assertEqual(install_from(self.data, 'season3', manifest(2, second), second),
                         ['collision/mayday.bccol'])
        self.assertEqual(installer.intact(self.data, 'season3', 'main_1963')[0]['version'], 2)
        self.assertFalse((self.data / 'navigation/season3/arena.bcnav').exists(),
                         "the old version's file is gone")
        other = manifest(1, [('collision/arena.bccol', b'arena')])
        other['build'] = 's02_65'
        self.assertIsNotNone(installer.intact(self.data, 'season3', 's02_65'))
        self.assertFalse(installer.intact(self.data, 'season3', 's02_65')[1],
                         'the record names its build')
        (self.data / 'collision/season3/arena.bccol').write_bytes(b'changed')
        self.assertFalse(installer.intact(self.data, 'season3', 'main_1963')[1])

    def test_a_build_copies_identical_files_another_build_has_installed(self):
        shared = [('collision/arena.bccol', b'same arena')]
        install_from(self.data, 'season3', manifest(1, shared), shared)
        other = manifest(1, [('collision/arena.bccol', b'same arena'),
                             ('collision/foundry.bccol', b'foundry')])
        other['build'] = 'main_2000'
        fetched = install_from(self.data, 'season3b', other,
                               [('collision/foundry.bccol', b'foundry')])
        self.assertEqual(fetched, ['collision/foundry.bccol'])
        self.assertEqual((self.data / 'collision/season3b/arena.bccol').read_bytes(), b'same arena')

    def test_a_failed_fetch_or_a_wrong_file_changes_nothing(self):
        files = [('collision/arena.bccol', b'arena'), ('collision/mayday.bccol', b'mayday')]
        with self.assertRaises(KeyError):
            install_from(self.data, 'season3', manifest(1, files), files[:1])
        self.assertIsNone(installer.installed_record(self.data, 'season3'))
        self.assertFalse((self.data / 'collision/season3/arena.bccol').exists())
        self.assertFalse(list(self.data.rglob('*.partial')))
        wrong = manifest(1, [('collision/arena.bccol', b'other')])
        with self.assertRaises(ValueError):
            installer.apply(self.data, 'season3', wrong, lambda name, file: b'arena')
        self.assertIsNone(installer.installed_record(self.data, 'season3'))

    def test_downloaded_manifests_name_their_release_and_only_map_data_in_valid_releases(self):
        good = manifest(2, [('collision/carlyle-s-lab.bccol', b'lab')])
        installer.validate(good, 'main_1963', 2)
        with self.assertRaises(ValueError):
            installer.validate(good, 's02_65', 2)
        with self.assertRaises(ValueError):
            installer.validate(good, 'main_1963', 3)
        for name in ['../arena.bccol', 'collision/season3/arena.bccol', 'collision/arena.exe',
                     'collision/.bccol', 'navigation/arena.navmesh', 'collision/Arena.bccol',
                     'textures/arena.bccol']:
            bad = manifest(2, [(name, b'x')])
            with self.assertRaises(ValueError, msg=name):
                installer.validate(bad, 'main_1963', 2)
        for file in [{'release': '../evil'}, {'size': (1 << 30) + 1}, {'sha256': 'X' * 64}]:
            bad = manifest(2, [('collision/arena.bccol', b'x')])
            bad['files']['collision/arena.bccol'].update(file)
            with self.assertRaises(ValueError, msg=str(file)):
                installer.validate(bad, 'main_1963', 2)

    def test_release_tags_name_a_client_build_and_a_published_version(self):
        self.assertEqual(installer.tag('main_1963-v2'), ('main_1963', 2))
        self.assertEqual(installer.tag('s02_65-v1'), ('s02_65', 1))
        for invalid in ['main_1963-v0', 'main_1963', 'Main_1963-v1', '-v1', 'main_1963-v1b',
                        'main-1963-v1', '../x-v1']:
            self.assertIsNone(installer.tag(invalid), invalid)


if __name__ == '__main__':
    unittest.main()
