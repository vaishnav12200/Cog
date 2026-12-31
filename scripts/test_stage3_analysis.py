import copy
import unittest
from stage3_analysis import validate


def fixture():
    rows=[]
    for repeat in range(5):
        for sizes in ([65536],[32,65536]):
            for mode in ('direct','unix_socket_threads'):
                rows.append(dict(repeat=repeat,tenants=[dict(elements=n,completed=1,samples_ns=[1]) for n in sizes],profiled=False,mode=mode,cleanup_ok=True,samples_per_tenant=1,profiles=[]))
    return rows


class AnalysisTests(unittest.TestCase):
    def test_complete_unprofiled_pairs(self):
        validate(fixture(),False,1)
    def test_duplicate_missing_and_incomplete_are_rejected(self):
        rows=fixture()
        for invalid in (rows[:-1],rows+[rows[0]]):
            with self.assertRaises(ValueError):validate(invalid,False,1)
        rows=copy.deepcopy(rows); rows[0]['tenants'][0]['completed']=0
        with self.assertRaises(ValueError):validate(rows,False,1)



class ProfileJoinTests(unittest.TestCase):
    def records(self):
        rows=[]
        for repeat in range(6):
            for sizes in ([65536],[32,65536]):
                for mode in ('direct','unix_socket_threads'):
                    for profiling in (False,True):
                        profiles=[]
                        if profiling:
                            for tenant in range(len(sizes)):
                                for role in (['direct'] if mode=='direct' else ['client','server']):
                                    profiles.append(dict(first_sequence=4,last_sequence=4,capacity=2,sample_every=1,eligible=1,sampled_out=0,omitted=0,
                                        records=[dict(role=role,session=tenant+1,tenant=tenant,sequence=4,started_ns=1,finished_ns=2)]))
                        rows.append(dict(repeat=repeat,tenants=[dict(elements=n,completed=1,samples_ns=[1]) for n in sizes],profiled=profiling,mode=mode,cleanup_ok=True,samples_per_tenant=1,profiles=profiles))
        return rows
    def test_complete_profile_joins(self):
        validate(self.records(),True,1)
    def test_missing_duplicate_and_wrong_phase_fail(self):
        for mutation in ('missing','duplicate','phase'):
            rows=self.records()
            row=next(r for r in rows if r['mode']=='unix_socket_threads' and r['profiled'])
            if mutation=='missing':row['profiles'].pop()
            if mutation=='duplicate':row['profiles'][0]['records']*=2
            if mutation=='phase':row['profiles'][0]['records'][0]['sequence']=3
            with self.assertRaises(ValueError):validate(rows,True,1)



class ProcessAnalysisTests(unittest.TestCase):
    def test_process_rows_require_explicit_transport(self):
        rows=fixture()
        for row in rows:
            if row['mode']=='unix_socket_threads':row['mode']='unix_socket_processes'
        validate(rows,False,1,processes=True)
        with self.assertRaises(ValueError):validate(rows,False,1)
    def test_balanced_unprofiled_process_pairs(self):
        rows=fixture()
        extra=[copy.deepcopy(r) for r in rows if r['repeat']==0]
        for r in extra:r['repeat']=5
        rows+=extra
        for row in rows:
            if row['mode']=='unix_socket_threads':row['mode']='unix_socket_processes'
        validate(rows,True,1,processes=True,profile_runs=False)

if __name__=='__main__':unittest.main()
