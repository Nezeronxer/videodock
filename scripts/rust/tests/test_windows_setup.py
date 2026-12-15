from pathlib import Path
import unittest


class WindowsSetupTests(unittest.TestCase):
    def test_installer_release_contract(self):
        installer = Path(__file__).resolve().parents[1] / 'windows-installer.iss'
        lines = installer.read_text(encoding='utf-8').splitlines()

        output = next(line.split('=', 1)[1] for line in lines if line.startswith('OutputBaseFilename='))
        self.assertEqual(output + '.exe', 'VideoDock-{#AppVersion}-windows-x64-Setup.exe')
        self.assertIn(r'DefaultDirName={localappdata}\Programs\VideoDock', lines)
        self.assertIn('PrivilegesRequired=lowest', lines)
        self.assertTrue(any(r'Name: "{autoprograms}\VideoDock"; Filename: "{app}\VideoDock.exe"' in line
                            for line in lines))


if __name__ == '__main__':
    unittest.main()
