"""cmp_tin.py <native.json> <engine.json> [px,py ...]: vertex-by-vertex and triangle diff."""
import json, sys, struct
import numpy as np
N = json.load(open(sys.argv[1])); E = json.load(open(sys.argv[2]))
n = np.array(N['points'], float); e = np.array(E['points'], float)
print('native pts', len(n), 'tris', len(N['triangles']), '| engine pts', len(e), 'tris', len(E['triangles']))
if len(n) == len(e):
    dx = n[:, :3] - e
    same = (n[:, :3] == e).all(axis=1)
    print('index-aligned identical (x,y,z bits):', int(same.sum()), 'of', len(n))
    for i in np.where(~same)[0][:40]:
        print(f'  #{i} N {n[i,0]!r} {n[i,1]!r} {n[i,2]!r} m={n[i,3]!r}\n      E {e[i,0]!r} {e[i,1]!r} {e[i,2]!r}  dxy={np.hypot(dx[i,0],dx[i,1]):.3e} dz={dx[i,2]:.3e}')
    NT = [tuple(t[:3]) for t in N['triangles']]; ET = [tuple(t) for t in E['triangles']]
    print('triangles identical in order:', NT == ET, ' as sets:', set(map(lambda t: tuple(sorted(t)), NT)) == set(map(lambda t: tuple(sorted(t)), ET)))
    if NT != ET:
        k = next(i for i, (a, b) in enumerate(zip(NT, ET)) if a != b) if any(a != b for a, b in zip(NT, ET)) else min(len(NT), len(ET))
        print('  first triangle diff at', k, NT[k:k+3], ET[k:k+3])
    print('edge types', sorted(set(t[3] for t in N['triangles'])))
else:
    from scipy.spatial import cKDTree
    te = cKDTree(e[:, :2]); tn = cKDTree(n[:, :2])
    dn, ie = te.query(n[:, :2]); de, ino = tn.query(e[:, :2])
    print('native pts w/o engine match (>1e-6):', int((dn > 1e-6).sum()), ' engine w/o native:', int((de > 1e-6).sum()))
    for i in np.where(dn > 1e-6)[0][:30]: print('  N only', i, n[i].tolist(), 'nearest E', ie[i], round(float(dn[i]), 6))
    for i in np.where(de > 1e-6)[0][:30]: print('  E only', i, e[i].tolist(), 'nearest N', ino[i], round(float(de[i]), 6))
