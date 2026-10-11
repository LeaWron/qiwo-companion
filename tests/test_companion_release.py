import hashlib
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('shared_release', Path(__file__).resolve().parents[1] / 'tools/companion_release.py')
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)


class SharedRelease(unittest.TestCase):
    def setUp(self):
        self.lock = {'version': '0.1.11', 'sourceCommit': 'a' * 40}
        self.binary = b'assistant fixture'
        self.meta = {'tag_name': 'companion-v0.1.11', 'draft': True, 'prerelease': False,
                     'assets': [{'name': name, 'size': len(self.binary), 'digest': 'sha256:' + hashlib.sha256(self.binary).hexdigest()}
                                for name in release.names('0.1.11').values()]}

    def test_requires_all_three_platforms_and_exact_source(self):
        manifest = release.build_manifest('0.1.11', 'a' * 40, self.meta)
        release.validate_manifest(manifest, self.lock)
        with self.assertRaisesRegex(RuntimeError, 'source differs'):
            release.validate_manifest(manifest, {**self.lock, 'sourceCommit': 'b' * 40})
        self.meta['assets'].pop()
        with self.assertRaisesRegex(RuntimeError, 'Incomplete'):
            release.build_manifest('0.1.11', 'a' * 40, self.meta)

    def test_cannot_replace_published_release_or_include_preview(self):
        for field, value in [('draft', False), ('prerelease', True)]:
            with self.assertRaisesRegex(RuntimeError, 'stable draft'):
                release.build_manifest('0.1.11', 'a' * 40, {**self.meta, field: value})

    def test_metadata_checksum_and_draft_are_enforced(self):
        manifest = release.build_manifest('0.1.11', 'a' * 40, self.meta)
        data = json.dumps(manifest).encode()
        meta = {**self.meta, 'draft': False, 'assets': [{'name': 'companion-manifest.json', 'size': len(data),
                'digest': 'sha256:' + hashlib.sha256(data).hexdigest()}]}
        with patch.object(release, 'read_url', side_effect=[json.dumps(meta).encode(), data]):
            self.assertEqual(release.load_manifest(self.lock), manifest)
        with patch.object(release, 'read_url', side_effect=[json.dumps(meta).encode(), b'changed']):
            with self.assertRaisesRegex(RuntimeError, 'checksum'):
                release.load_manifest(self.lock)
        with patch.object(release, 'read_url', return_value=json.dumps(self.meta).encode()):
            with self.assertRaisesRegex(RuntimeError, 'formally published'):
                release.load_manifest(self.lock)

    def test_bad_binary_never_replaces_existing_assistant(self):
        import io
        manifest = release.build_manifest('0.1.11', 'a' * 40, self.meta)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            target = root / release.names('0.1.11')['Windows']
            target.write_bytes(b'previous')
            with patch.object(release, 'load_manifest', return_value=manifest), \
                    patch.object(release.urllib.request, 'urlopen', return_value=io.BytesIO(b'corrupt')):
                with self.assertRaisesRegex(RuntimeError, 'checksum'):
                    release.download(self.lock, 'Windows', root)
            self.assertEqual(target.read_bytes(), b'previous')
            self.assertEqual(list(root.iterdir()), [target])

    def test_new_linux_self_update_release_requires_portable_asset(self):
        version = '0.1.17'
        meta = dict(self.meta, tag_name='companion-v'+version,
                    assets=[dict(name=name, size=42, digest='sha256:'+'b'*64)
                            for name in release.names(version).values()])
        with self.assertRaisesRegex(RuntimeError, 'independent Linux'):
            release.build_manifest(version, 'a'*40, meta)
        meta['assets'].append(dict(name=f'qiwo-companion_{version}_linux-bin.tar.gz', size=42, digest='sha256:'+'b'*64))
        release.build_manifest(version, 'a'*40, meta)


if __name__ == '__main__':
    unittest.main()
