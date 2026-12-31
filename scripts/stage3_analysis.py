"""Strict joins and comparison summaries for Stage 3 measurement records."""
import statistics


def validate(rows, balanced, samples, processes=False, profile_runs=True):
    socket_mode="unix_socket_processes" if processes else "unix_socket_threads"
    repeats = 6 if balanced else 5
    expected = {(repeat, sizes, profiling, mode)
                for repeat in range(repeats) for sizes in ((65536,), (32, 65536))
                for profiling in ([False, True] if balanced and profile_runs else [False])
                for mode in ('direct', socket_mode)}
    seen = set()
    for row in rows:
        sizes = tuple(t['elements'] for t in row['tenants'])
        key = row['repeat'], sizes, row['profiled'], row['mode']
        if key in seen or key not in expected:
            raise ValueError('duplicate or unexpected comparison record')
        seen.add(key)
        if not row['cleanup_ok'] or row['samples_per_tenant'] != samples or any(t['completed'] != samples or len(t['samples_ns']) != samples for t in row['tenants']):
            raise ValueError('incomplete measurement or failed cleanup')
        if row['profiled']:
            joined = {}
            if len(row['profiles']) != len(sizes) * (1 if row['mode']=='direct' else 2):
                raise ValueError('missing profile captures')
            config=row['profiles'][0]
            if any(c['capacity']!=config['capacity'] or c['sample_every']!=config['sample_every'] for c in row['profiles']):
                raise ValueError('mismatched sampling configurations')
            for capture in row['profiles']:
                records = capture['records']
                eligible = capture['last_sequence'] - capture['first_sequence'] + 1
                if capture['eligible'] != eligible or eligible != samples:
                    raise ValueError('capture includes wrong measurement phase')
                sequences = [r['sequence'] for r in records]
                wanted = list(range(capture['first_sequence'], capture['last_sequence'] + 1, capture['sample_every']))
                if sequences != wanted[:capture['capacity']]:
                    raise ValueError('missing, duplicate, or unordered request records')
                if capture['sampled_out'] != eligible - len(wanted) or capture['omitted'] != max(0, len(wanted)-capture['capacity']):
                    raise ValueError('invalid sampling or omission accounting')
                previous = 0
                for record in records:
                    if record['started_ns'] < previous or record['finished_ns'] < record['started_ns']:
                        raise ValueError('nonchronological capture')
                    previous = record['finished_ns']
                    identity = record['session'], record['tenant'], record['sequence']
                    roles = joined.setdefault(identity, set())
                    if record['role'] in roles:
                        raise ValueError('duplicate role for request')
                    roles.add(record['role'])
            roles = {'direct'} if row['mode'] == 'direct' else {'client', 'server'}
            if any(value != roles for value in joined.values()):
                raise ValueError('incomplete client/server sequence join')
            expected_count = min((samples+config['sample_every']-1)//config['sample_every'], config['capacity']) * len(sizes)
            if len(joined) != expected_count:
                raise ValueError('unexpected joined sample count')
        elif row['profiles']:
            raise ValueError('disabled profiling emitted records')
    if seen != expected:
        raise ValueError('incomplete comparison pairs')


def summarize(rows):
    socket_mode=next(r["mode"] for r in rows if r["mode"]!="direct")
    comparisons = []
    for sizes in ((65536,), (32, 65536)):
        matching = [r for r in rows if tuple(t['elements'] for t in r['tenants']) == sizes]
        for profiling in sorted({r['profiled'] for r in matching}):
            group = [r for r in matching if r['profiled'] == profiling]
            direct = [r['jobs_per_second'] for r in group if r['mode'] == 'direct']
            ipc = [r['jobs_per_second'] for r in group if r['mode'] == socket_mode]
            loss = 1 - statistics.median(ipc)/statistics.median(direct)
            pairs = []
            for repeat in sorted({r['repeat'] for r in group}):
                pair = {r['mode']: r for r in group if r['repeat'] == repeat}
                pairs.append({'repeat': repeat, 'order': pair['direct']['pair_order'],
                              'loss': 1-pair[socket_mode]['jobs_per_second']/pair['direct']['jobs_per_second']})
            comparisons.append({'elements': sizes, 'profiled': profiling,
                                'direct_median_jobs_s': statistics.median(direct),
                                'socket_median_jobs_s': statistics.median(ipc),
                                'throughput_loss_fraction': loss,
                                'within_initial_15_percent_target': loss <= .15, 'pairs': pairs})
    phases = []
    for sizes in ((65536,), (32, 65536)):
        for tenant in range(len(sizes)):
            for role in ('client', 'server'):
                records = [record for r in rows if r['mode'] == socket_mode and r['profiled']
                           and tuple(t['elements'] for t in r['tenants']) == sizes
                           for c in r['profiles'] for record in c['records'] if record['role'] == role and record['tenant'] == tenant]
                if not records:
                    continue
                values = {field: statistics.median(r[field] for r in records)
                          for field in ('lock_wait_ns', 'lock_hold_ns', 'gateway_ns', 'round_trip_ns')}
                for side in ('read', 'write'):
                    for field in ('codec_ns', 'io_ns'):
                        values[f'{side}_{field}'] = statistics.median(r[side][field] for r in records)
                phases.append({'elements': sizes, 'tenant': tenant, 'role': role, 'median_ns': values})
    overhead = []
    if any(r['profiled'] for r in rows):
        for sizes in ((65536,), (32,65536)):
            for mode in ('direct',socket_mode):
                group = [r for r in rows if tuple(t['elements'] for t in r['tenants']) == sizes and r['mode'] == mode]
                off = [r['jobs_per_second'] for r in group if not r['profiled']]
                on = [r['jobs_per_second'] for r in group if r['profiled']]
                overhead.append({'elements': sizes, 'mode': mode, 'profiling_throughput_change_fraction': statistics.median(on)/statistics.median(off)-1})
    return comparisons, phases, overhead
