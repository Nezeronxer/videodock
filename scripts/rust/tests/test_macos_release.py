import hashlib
import importlib.util
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch


def load(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).resolve().parents[1] / (name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


packager = load('package-macos-release')
publisher = load('publish-release')


class MacReleaseTests(unittest.TestCase):
    def test_025_requires_project_signed_zip_on_both_architectures(self):
        steps = ['Import VideoDock signing identity', 'Build and verify application bundle',
                 'Verify native macOS interface and real Engine in English and Russian',
                 'Verify native macOS automatic update and rollback',
                 'Verify project-signed macOS release ZIP', 'Upload verified macOS release ZIP']
        jobs = [{'name': f'macos ({arch}, runner)', 'steps': [
            {'name': step, 'conclusion': 'success'} for step in steps]} for arch in ('x64', 'arm64')]
        publisher.require_macos_release_steps(jobs, '0.2.5')
        publisher.require_macos_release_steps(jobs, '0.2.8')
        publisher.require_macos_release_steps(jobs, '0.2.9')
        publisher.require_macos_release_steps(jobs, '0.2.12')
        with self.assertRaises(RuntimeError):
            publisher.require_macos_release_steps(jobs, '0.2.14')
        dmg_jobs = [{'name': job['name'], 'steps': [dict(step, name=step['name'].replace('ZIP', 'DMG'))
                     for step in job['steps']]} for job in jobs]
        publisher.require_macos_release_steps(dmg_jobs, '0.2.14')
        publisher.require_macos_release_steps(dmg_jobs, '0.2.15')
        publisher.require_macos_release_steps(dmg_jobs, '0.2.16')
        publisher.require_macos_release_steps(dmg_jobs, '0.2.17')
        publisher.require_macos_release_steps(dmg_jobs, '0.2.18')
        with self.assertRaises(RuntimeError):
            publisher.require_macos_release_steps(jobs, '0.2.6')
        jobs[1]['steps'][-2]['conclusion'] = 'failure'
        with self.assertRaises(RuntimeError):
            publisher.require_macos_release_steps(jobs, '0.2.5')

    def test_signs_nested_code_before_parent_and_ignores_symlinks(self):
        with tempfile.TemporaryDirectory() as directory:
            app = Path(directory) / 'VideoDock.app'
            helper = app / 'Contents/Frameworks/Qt.framework/Versions/A/Helpers/QtWebEngineProcess.app'
            executable = helper / 'Contents/MacOS/QtWebEngineProcess'
            executable.parent.mkdir(parents=True)
            executable.write_bytes(bytes.fromhex('cffaedfe'))
            executable.with_name('alias').symlink_to(executable)
            helper.with_name('alias.app').symlink_to(helper, target_is_directory=True)
            helper.with_name('info.txt').write_text('Not executable code')
            framework = app / 'Contents/Frameworks/Qt.framework'
            with patch.object(packager, 'run') as run:
                packager.sign(app, 'A1B2C3D4E5', 'F' * 40)
            commands = [call.args for call in run.call_args_list]
            self.assertEqual([command[-1] for command in commands[:-1]], [executable, helper, framework, app])
            for command in commands[:-1]:
                self.assertIn('--timestamp', command)
                self.assertIn('runtime', command)
                self.assertIn('--preserve-metadata=identifier,entitlements', command)
            self.assertIn('and certificate leaf[subject.OU] = "A1B2C3D4E5"', commands[-1][-2])

    def test_failed_gatekeeper_does_not_leave_an_uploadable_package(self):
        with tempfile.TemporaryDirectory() as directory:
            app = Path(directory) / 'VideoDock.app'
            output = Path(directory) / 'public/VideoDock-macos-arm64.dmg'
            with (patch.object(packager, 'run') as run,
                  patch.object(packager, 'notarize'),
                  patch.object(packager, 'zip_app', side_effect=lambda _, zip_path: zip_path.write_bytes(b'zip')),
                  patch.object(packager, 'verify_distribution',
                               side_effect=subprocess.CalledProcessError(3, 'syspolicy_check')) as gate):
                with self.assertRaises(subprocess.CalledProcessError):
                    packager.package(app, output, 'A1B2C3D4E5')
            self.assertFalse(output.parent.exists())
            self.assertEqual(gate.call_args.args[0], app)
            self.assertEqual(gate.call_args.args[0].name, 'VideoDock.app')
            self.assertTrue(any(call.args[1:3] == ('stapler', 'staple') for call in run.call_args_list))

    def test_notary_rejection_fails_and_removes_private_key(self):
        response = '{"status":"Invalid","id":"01234567-89ab-cdef-0123-456789abcdef"}'
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            with (patch.dict(os.environ, {'VIDEODOCK_NOTARY_KEY': 'a2V5',
                                         'VIDEODOCK_NOTARY_KEY_ID': 'key-id',
                                         'VIDEODOCK_NOTARY_ISSUER': 'issuer'}),
                  patch.object(packager.subprocess, 'run',
                               return_value=subprocess.CompletedProcess([], 0, response, ''))):
                with self.assertRaisesRegex(RuntimeError, 'Apple did not accept notarization'):
                    packager.notarize(root / 'submission.zip', root)
            self.assertFalse((root / 'notary.p8').exists())

    def test_publisher_requires_the_verified_dmg(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            name = 'VideoDock-macos-arm64.dmg'
            archive = root / name
            archive.write_bytes(b'verified zip')
            with self.assertRaisesRegex(RuntimeError, 'Missing macOS verification checksum'):
                publisher.verify_macos_archive(name, root)
            digest = hashlib.sha256(archive.read_bytes()).hexdigest()
            (root / 'SHA256SUMS').write_text(f'{digest}  {name}\n')
            publisher.verify_macos_archive(name, root)
            archive.write_bytes(b'other zip')
            with self.assertRaisesRegex(RuntimeError, 'differs'):
                publisher.verify_macos_archive(name, root)

    def test_publisher_requires_successful_notarization_on_both_runners(self):
        jobs = [{'name': f'macos ({arch}, macos-15)',
                 'steps': [{'name': name, 'conclusion': 'success'} for name in publisher.MACOS_RELEASE_STEPS]}
                for arch in ('x64', 'arm64')]
        publisher.require_macos_release_steps(jobs)
        with self.assertRaisesRegex(RuntimeError, 'arm64 notarized release gates'):
            publisher.require_macos_release_steps(jobs[:1])
        for job in jobs:
            notarization = next(step for step in job['steps'] if step['name'] == 'Notarize and verify macOS release DMG')
            for status in ('skipped', 'failure'):
                notarization['conclusion'] = status
                with self.assertRaisesRegex(RuntimeError, 'notarized release gates'):
                    publisher.require_macos_release_steps(jobs)
            notarization['conclusion'] = 'success'


if __name__ == '__main__':
    unittest.main()
