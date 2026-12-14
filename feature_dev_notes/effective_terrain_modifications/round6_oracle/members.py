"""List public members (reflection only) of the ground-line modification layer and Tin."""
import sys
from ras_commander.dotnet.clr_bootstrap import find_hecras_install, load_clr
load_clr(find_hecras_install("7.0.1"))
import RasMapperLib, System
from System.Reflection import BindingFlags
for name in ['RasMapperLib.GroundLineModificationLayer', 'RasMapperLib.ElevationModificationLayer', 'RasMapperLib.Tin']:
    t = None
    for asm in System.AppDomain.CurrentDomain.GetAssemblies():
        t = asm.GetType(name) or t
    if t is None:
        # search by short name
        for asm in System.AppDomain.CurrentDomain.GetAssemblies():
            try:
                for tt in asm.GetTypes():
                    if tt.FullName and tt.FullName.endswith(name.split('.')[-1]) and tt.Name == name.split('.')[-1]: t = tt
            except Exception: pass
    print('==', name, t, t.BaseType if t else None)
    if t is None: continue
    for m in t.GetMethods(BindingFlags.Public | BindingFlags.Instance | BindingFlags.Static | BindingFlags.DeclaredOnly):
        if m.IsSpecialName: continue
        ps = ', '.join(f'{p.ParameterType.Name} {p.Name}' for p in m.GetParameters())
        print(f'  {m.ReturnType.Name} {m.Name}({ps})')
