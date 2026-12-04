import ctypes, struct, sys
from ctypes import wintypes as w
k = ctypes.WinDLL('kernel32', use_last_error=True)
k.BeginUpdateResourceW.restype = w.HANDLE; k.BeginUpdateResourceW.argtypes = [w.LPCWSTR, w.BOOL]
k.UpdateResourceW.argtypes = [w.HANDLE, ctypes.c_void_p, ctypes.c_void_p, w.WORD, ctypes.c_void_p, w.DWORD]
k.EndUpdateResourceW.argtypes = [w.HANDLE, w.BOOL]
exe, ico = sys.argv[1], sys.argv[2]
d = open(ico, 'rb').read()
_, _, n = struct.unpack_from('<HHH', d, 0)
h = k.BeginUpdateResourceW(exe, False)
assert h, ctypes.get_last_error()
grp = struct.pack('<HHH', 0, 1, n)
for i in range(n):
    bw, bh, cc, rs, pl, bc, size, off = struct.unpack_from('<BBBBHHII', d, 6 + 16 * i)
    data = d[off:off + size]
    buf = ctypes.create_string_buffer(data, len(data))
    assert k.UpdateResourceW(h, 3, i + 1, 0, buf, len(data)), ctypes.get_last_error()
    grp += struct.pack('<BBBBHHIH', bw, bh, cc, rs, pl, bc, size, i + 1)
gb = ctypes.create_string_buffer(grp, len(grp))
assert k.UpdateResourceW(h, 14, 1, 0, gb, len(grp)), ctypes.get_last_error()
assert k.EndUpdateResourceW(h, False), ctypes.get_last_error()
print('icon set', exe)
