import contextlib
import importlib.util
import io
import json
import pathlib
import subprocess
import sys
import unittest
from unittest.mock import patch

spec=importlib.util.spec_from_file_location('runtime_preflight',pathlib.Path(__file__).with_name('check-runtime.py'))
runtime=importlib.util.module_from_spec(spec);spec.loader.exec_module(runtime)

class RuntimePreflightTests(unittest.TestCase):
    def invoke(self,machine='x86_64',namespace_code=0):
        output=io.StringIO();code=0
        with patch.object(sys,'argv',['check-runtime.py']),patch.object(runtime.platform,'system',return_value='Linux'),patch.object(runtime.platform,'machine',return_value=machine),patch.object(runtime.Path,'is_file',return_value=True),patch.object(runtime.shutil,'which',return_value='/usr/bin/sha256sum'),patch.object(runtime.subprocess,'run',return_value=subprocess.CompletedProcess([],namespace_code,'','namespace denied' if namespace_code else '')),contextlib.redirect_stdout(output):
            try:runtime.main()
            except SystemExit as error:code=error.code
        return code,json.loads(output.getvalue())
    def test_supported_profile_is_preflight_only(self):
        code,report=self.invoke();self.assertEqual(code,0);self.assertTrue(report['passed'])
        self.assertEqual(report['scope'],'runtime_preflight_only_not_fresh_host_acceptance')
    def test_wrong_architecture_or_failed_namespace_cannot_pass(self):
        for machine,code in [('aarch64',0),('x86_64',1)]:
            status,report=self.invoke(machine,code);self.assertEqual(status,1);self.assertFalse(report['passed'])
    def test_libc_versions_compare_numerically(self):
        self.assertGreater(runtime.version('2.43'),runtime.version('2.9'))
        self.assertLess(runtime.version('2.39'),runtime.version('2.43'))

if __name__=='__main__':unittest.main()
