import pathlib
import subprocess
import sys
import tempfile
import unittest

SCRIPT=pathlib.Path(__file__).with_name('stage3_ab.py')

class BaselineGuardTests(unittest.TestCase):
    def check_rejected(self, flags):
        with tempfile.TemporaryDirectory() as root:
            output=pathlib.Path(root)/'must-not-be-created'
            result=subprocess.run([sys.executable,'-B',str(SCRIPT),'--output',str(output),*flags],capture_output=True,text=True)
            self.assertNotEqual(result.returncode,0)
            self.assertFalse(output.exists())
    def test_audit_ab_requires_logging_enabled(self):
        self.check_rejected(['--audit-ab'])
    def test_audit_ab_cannot_buffer_its_baseline(self):
        self.check_rejected(['--audit-ab','--audit','--buffered-audit'])

if __name__=='__main__':unittest.main()
