# Round 6 diagnostic oracle scripts (read-only)

These are evidence for round 6 of `../2026-11-native-parity.md`. They are
diagnosis only and are not used by any workflow or test. They load
RasMapperLib through ras-commander's `load_clr(find_hecras_install("7.0.1"))`
and run on scratch copies of terrain HDFs. Nothing is written back to an HDF.
Each script's docstring lists the native methods it calls. `cmp_tin.py`,
`pix.py`, `ties.py` and `tie_variants.py` are offline comparisons and call no
native code.
