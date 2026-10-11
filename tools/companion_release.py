#!/usr/bin/env python3
"""Publish complete shared releases and fetch an explicitly pinned assistant."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import urllib.request

REPOSITORY = 'LeaWron/qiwo-releases'
MAX_SIZE = 256 * 1024 * 1024


def names(version):
    if not re.fullmatch(r'\d+\.\d+\.\d+', version):
        raise RuntimeError('Invalid shared assistant version')
    return {'Windows': f'qiwo-companion_{version}_portable.exe',
            'macOS': f'qiwo-companion_{version}_macos-app.tar.gz',
            'Linux': f'qiwo-companion_{version}_amd64.deb'}


def validate_manifest(manifest, lock):
    expected = names(lock['version'])
    source = lock['sourceCommit']
    if not re.fullmatch(r'[0-9a-f]{40}', source):
        raise RuntimeError('Assistant source must be an exact commit')
    if (manifest.get('schema') != 1 or manifest.get('version') != lock['version']
            or manifest.get('sourceCommit') != source):
        raise RuntimeError('Shared assistant version or source differs from lock')
    assets = manifest.get('assets', {})
    for name in expected.values():
        asset = assets.get(name, {})
        if (not re.fullmatch(r'[0-9a-f]{64}', asset.get('sha256', ''))
                or type(asset.get('size')) is not int or not 0 < asset['size'] <= MAX_SIZE):
            raise RuntimeError('Incomplete shared assistant release: ' + name)
    if tuple(map(int, lock['version'].split('.'))) >= (0, 1, 17):
        portable = assets.get(f"qiwo-companion_{lock['version']}_linux-bin.tar.gz", {})
        if (not re.fullmatch(r'[0-9a-f]{64}', portable.get('sha256', ''))
                or type(portable.get('size')) is not int or not 0 < portable['size'] <= MAX_SIZE):
            raise RuntimeError('Incomplete independent Linux assistant release')
    return manifest


def build_manifest(version, source, release):
    if not release.get('draft') or release.get('prerelease'):
        raise RuntimeError('Only a stable draft may be finalized')
    if release.get('tag_name') != 'companion-v' + version:
        raise RuntimeError('Release tag differs from assistant version')
    assets = {}
    for asset in release['assets']:
        digest = asset.get('digest') or ''
        if not digest.startswith('sha256:'):
            raise RuntimeError('Release asset has no SHA-256 digest')
        if asset['name'] in assets:
            raise RuntimeError('Duplicate release asset')
        assets[asset['name']] = {'sha256': digest[7:], 'size': asset['size']}
    result = {'schema': 1, 'version': version, 'sourceCommit': source, 'assets': assets}
    return validate_manifest(result, {'version': version, 'sourceCommit': source})


def read_url(url, limit):
    request = urllib.request.Request(url, headers={'User-Agent': 'Qiwo-shared-assistant'})
    with urllib.request.urlopen(request, timeout=60) as response:
        data = response.read(limit + 1)
    if len(data) > limit:
        raise RuntimeError('Assistant metadata exceeds limit')
    return data


def load_manifest(lock):
    names(lock['version'])
    tag = 'companion-v' + lock['version']
    release = json.loads(read_url(f'https://api.github.com/repos/{REPOSITORY}/releases/tags/{tag}', 1024 * 1024))
    if release.get('draft') or release.get('prerelease') or release.get('tag_name') != tag:
        raise RuntimeError('Shared assistant must be formally published first')
    entries = [a for a in release['assets'] if a['name'] == 'companion-manifest.json']
    if len(entries) != 1:
        raise RuntimeError('Shared assistant release has no unique manifest')
    asset = entries[0]
    data = read_url(f'https://github.com/{REPOSITORY}/releases/download/{tag}/companion-manifest.json', 1024 * 1024)
    if len(data) != asset['size'] or asset.get('digest') != 'sha256:' + hashlib.sha256(data).hexdigest():
        raise RuntimeError('Assistant manifest checksum mismatch')
    return validate_manifest(json.loads(data), lock)


def download(lock, platform, directory):
    manifest = load_manifest(lock)
    name = names(lock['version'])[platform]
    expected = manifest['assets'][name]
    directory.mkdir(parents=True, exist_ok=True)
    target = directory / name
    request = urllib.request.Request(f'https://github.com/{REPOSITORY}/releases/download/companion-v{lock["version"]}/{name}',
                                    headers={'User-Agent': 'Qiwo-shared-assistant'})
    pending = None
    try:
        with urllib.request.urlopen(request, timeout=60) as response, tempfile.NamedTemporaryFile(dir=directory, delete=False) as handle:
            pending = Path(handle.name)
            count = 0
            digest = hashlib.sha256()
            while chunk := response.read(1024 * 1024):
                count += len(chunk)
                if count > expected['size']:
                    raise RuntimeError('Assistant download exceeds expected size')
                digest.update(chunk)
                handle.write(chunk)
            handle.flush()
            os.fsync(handle.fileno())
        if count != expected['size'] or digest.hexdigest() != expected['sha256']:
            raise RuntimeError('Assistant binary checksum mismatch')
        os.replace(pending, target)
        return target
    finally:
        if pending and pending.exists():
            pending.unlink()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='command', required=True)
    publish = sub.add_parser('manifest')
    publish.add_argument('--version', required=True)
    publish.add_argument('--source', required=True)
    publish.add_argument('--output', required=True, type=Path)
    fetch = sub.add_parser('fetch')
    fetch.add_argument('--lock', required=True, type=Path)
    fetch.add_argument('--platform', choices=('Windows', 'macOS', 'Linux'), required=True)
    fetch.add_argument('--output', required=True, type=Path)
    args = parser.parse_args()
    if args.command == 'manifest':
        # A draft's tag may not exist until publication. gh release view finds
        # drafts by their intended tag instead of calling the public tag endpoint.
        view = json.loads(subprocess.check_output(['gh', 'release', 'view', 'companion-v' + args.version,
            '--repo', REPOSITORY, '--json', 'tagName,isDraft,isPrerelease,assets'], text=True))
        release = {'tag_name': view['tagName'], 'draft': view['isDraft'],
                   'prerelease': view['isPrerelease'], 'assets': view['assets']}
        args.output.write_text(json.dumps(build_manifest(args.version, args.source, release), indent=2) + '\n')
    else:
        print(download(json.loads(args.lock.read_text()), args.platform, args.output))


if __name__ == '__main__':
    main()
