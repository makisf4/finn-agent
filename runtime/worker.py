"""Bootstrap inside the OS sandbox. Only Finn chooses paths and libraries."""
import ctypes
import json
import os
import resource
import sys

for which, value in (
    (resource.RLIMIT_CPU, 15),
    (resource.RLIMIT_FSIZE, 32 * 1024**2),
    (resource.RLIMIT_NOFILE, 64),
    (resource.RLIMIT_CORE, 0),
):
    resource.setrlimit(which, (value, value))
# Load only the trusted interpreter before applying the deny-by-default policy.
# No user input, third-party packages or model code is evaluated before this.
os.closerange(3, 65536)
sandbox = ctypes.CDLL("/usr/lib/libsandbox.dylib")
apply_profile = sandbox.sandbox_init_with_parameters
apply_profile.argtypes = [ctypes.c_char_p, ctypes.c_uint64, ctypes.POINTER(ctypes.c_char_p),
                          ctypes.POINTER(ctypes.c_char_p)]
apply_profile.restype = ctypes.c_int
params = (ctypes.c_char_p * 7)(b"JOB", os.getcwdb(), b"SCRATCH",
    os.path.join(os.getcwdb(), b"scratch"), b"RUNTIME", os.fsencode(sys.prefix), None)
error = ctypes.c_char_p()
if apply_profile(sys.argv[1].encode(), 0, params, ctypes.byref(error)) != 0:
    raise SystemExit("Cannot apply file sandbox")
sys.path.insert(0, os.path.join(sys.prefix, "packages"))
with open("request.json", encoding="utf-8") as request:
    job = json.load(request)
namespace = {"__name__": "__main__", "inputs": job["inputs"], "output": job["output"]}
exec(compile(job["code"], "<file task>", "exec"), namespace)
