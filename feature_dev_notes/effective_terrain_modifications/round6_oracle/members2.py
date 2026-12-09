"""Reflection only: RasterM constructors/properties, ProgressReporter constructors."""
from ras_commander.dotnet.clr_bootstrap import find_hecras_install, load_clr
load_clr(find_hecras_install("7.0.1"))
import RasMapperLib, System
from System.Reflection import BindingFlags
def find(n):
    for asm in System.AppDomain.CurrentDomain.GetAssemblies():
        try:
            for tt in asm.GetTypes():
                if tt.Name == n: return tt
        except Exception: pass
for n in ['RasterM', 'ProgressReporter']:
    t = find(n); print('==', t.FullName, 'base', t.BaseType)
    for c in t.GetConstructors(): print('  ctor(' + ', '.join(f'{p.ParameterType.Name} {p.Name}' for p in c.GetParameters()) + ')')
    for p in t.GetProperties(BindingFlags.Public | BindingFlags.Instance): print('  prop', p.PropertyType.Name, p.Name)
    for m in t.GetMethods(BindingFlags.Public | BindingFlags.Static | BindingFlags.DeclaredOnly): print('  static', m.ReturnType.Name, m.Name, '(' + ', '.join(p.ParameterType.Name for p in m.GetParameters()) + ')')
