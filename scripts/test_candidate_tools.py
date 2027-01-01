import pathlib
import subprocess
import sys
import tempfile
import unittest

SCRIPTS=pathlib.Path(__file__).parent
class CandidateGuardTests(unittest.TestCase):
    def test_reliability_invalid_limits_do_not_create_output(self):
        for flags in (['--seconds','0'],['--rate','0'],['--log-files','0'],['--log-bytes','1']):
            with tempfile.TemporaryDirectory() as root:
                output=pathlib.Path(root)/'unused'
                result=subprocess.run([sys.executable,'-B',str(SCRIPTS/'qualify-reliability.py'),'--output',str(output),*flags],capture_output=True,text=True)
                self.assertNotEqual(result.returncode,0);self.assertFalse(output.exists())
    def test_packaging_refuses_existing_destination_before_build(self):
        with tempfile.TemporaryDirectory() as root:
            result=subprocess.run([sys.executable,'-B',str(SCRIPTS/'package-candidate.py'),'--output',root],capture_output=True,text=True)
            self.assertNotEqual(result.returncode,0);self.assertEqual(list(pathlib.Path(root).iterdir()),[])

if __name__=='__main__':unittest.main()
