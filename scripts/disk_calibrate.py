#!/usr/bin/env python3
"""A simulated device's spec from a disk's measured numbers: the JSON that
scripts/windows/calibrate.ps1 writes (DiskSpd on Windows) becomes a `DISK_MODEL`
string for the benchmarks (docs/perf/device-model.md, docs/perf/windows-calibration.md).

    python scripts/disk_calibrate.py calibrate.json        # the spec, and the model against the disk
    python scripts/disk_calibrate.py --self-test

The device model (crates/index-core/src/device.rs) serves each read in one of `qd` slots, for
`lat_us` (or `seq_lat_us` when the read continues a stream) and then the transfer through one
link of `mbps`. From the run, all with one thread per outstanding read, unbuffered, as the
pager reads:

- QD1 4 KiB random reads, mean latency L: `lat_us` = L - one page's transfer.
- 1 MiB sequential reads at QD1, mean T: `mbps` = 1 MiB / (T - `seq_lat_us`), each read
  continuing the stream of the one before.
- 4 KiB sequential reads at QD1, mean S: `seq_lat_us` = S - one page's transfer.
- The IOPS plateau P (the most IOPS at 16 or more outstanding): `qd` = P x L, the slots that
  serve P reads a second when each holds its slot for L.

`lat_us`, `seq_lat_us` and `mbps` depend on each other through the page's transfer time;
a few rounds of substitution settle them. The table after the spec puts the model's IOPS at
each depth (min(depth, qd) / L, capped by the link) beside the measured ones.
"""

import json
import sys

PAGE = 4096
MIB = 1 << 20


def _mean_us(r):
    if r.get('mean_us'):
        return float(r['mean_us'])
    return 1e6 / float(r['iops']) if r.get('iops') else None


def spec(cal):
    """(spec string, details) from a calibrate.json dict."""
    rand = [r for r in cal['random_4k'] if r.get('form', 'threads') == 'threads']
    if not rand:
        rand = cal['random_4k']
    qd1 = next((r for r in rand if r['qd'] == 1), None)
    if qd1 is None or not cal.get('seq_1m'):
        raise ValueError('needs the 4 KiB random reads at QD1 and the 1 MiB sequential reads')
    lat1 = _mean_us(qd1)
    t1m = _mean_us(cal['seq_1m'])
    s4 = _mean_us(cal['seq_4k']) if cal.get('seq_4k') else None
    mbps = MIB / t1m
    for _ in range(50):
        page = PAGE / mbps
        lat = lat1 - page
        seq = (s4 - page) if s4 else lat
        mbps = MIB / (t1m - seq)
    deep = [r['iops'] for r in rand if r['qd'] >= 16] or [r['iops'] for r in rand]
    plateau = max(deep)
    slots = max(1, round(plateau * lat1 / 1e6))
    s = f'qd={slots},lat_us={lat:.0f}'
    if s4:
        s += f',seq_lat_us={max(seq, 0):.0f}'
    s += f',mbps={mbps:.0f}'
    model = []
    for r in sorted(cal['random_4k'], key=lambda r: (r.get('form', ''), r['qd'])):
        m = min(min(r['qd'], slots) * 1e6 / lat1, mbps * 1e6 / PAGE)
        model.append((r.get('form', 'threads'), r['qd'], r['iops'], m))
    return s, {'lat1_us': lat1, 'plateau_iops': plateau, 'model': model,
               'seq_1m_mbps_model': MIB / ((seq if s4 else lat) + MIB / mbps)}


def main(argv):
    if argv == ['--self-test']:
        self_test()
        return 0
    if len(argv) != 1:
        print(__doc__)
        return 2
    with open(argv[0], encoding='utf-8-sig') as f:
        cal = json.load(f)
    s, d = spec(cal)
    print(f'DISK_MODEL={s}')
    print(f'# {cal.get("machine", "?")} {cal.get("drive", "")} {cal.get("disk", {}).get("model", "")}'
          f' QD1 {d["lat1_us"]:.0f} us, plateau {d["plateau_iops"]:.0f} IOPS, '
          f'1 MiB sequential modeled {d["seq_1m_mbps_model"]:.0f} MB/s')
    print(f'# {"form":8} {"depth":>5} {"measured IOPS":>14} {"model IOPS":>11}')
    for form, qd, got, m in d['model']:
        print(f'# {form:8} {qd:5} {got:14.0f} {m:11.0f}')
    return 0


def self_test():
    # A SATA SSD (Kingston SUV500): 4,675 / 18,180 / 55,720 / 52,847 IOPS at 1 / 4 / 16 / 64,
    # 1 MiB sequential at 412 MB/s; a stream page about 35 us. The `sata-ssd` preset set from
    # the same run by hand is qd=13, lat_us=205, seq_lat_us=25, mbps=420.
    cal = {'random_4k': [{'form': 'threads', 'qd': q, 'iops': i}
                         for q, i in ((1, 4675), (4, 18180), (16, 55720), (64, 52847))],
           'seq_1m': {'qd': 1, 'mbps': 412, 'mean_us': MIB / 412.0},
           'seq_4k': {'qd': 1, 'mean_us': 35.0}}
    s, d = spec(cal)
    assert s == 'qd=12,lat_us=204,seq_lat_us=25,mbps=416', s
    assert abs(d['seq_1m_mbps_model'] - 412) < 1, d
    assert [round(m) for _, _, _, m in d['model']] == [4675, 18700, 56100, 56100], d['model']
    del cal['seq_4k']
    s, _ = spec(cal)
    assert s == 'qd=12,lat_us=205,mbps=448', s  # no stream: 1 MiB reads pay lat_us
    print('disk_calibrate self-test: ok')


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
