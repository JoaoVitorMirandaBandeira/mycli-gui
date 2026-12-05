"""Roda o my-gui nativo por X11 (XWayland) com cada cena de scenes.json em MYGUI_SCRIPT (o app
executa os passos e imprime "pronto") e salva um PNG por cena (XGetImage). Só precisa do Pillow.
O binário precisa ter sido compilado com `--features harness` (o `dist` ignora MYGUI_SCRIPT).

    python3 native.py BINÁRIO SAÍDA [light|dark]      (MYGUI_DSN vem do ambiente)
"""
import ctypes as C
import ctypes.util
import json
import os
import subprocess
import sys
import time

from PIL import Image

X = C.cdll.LoadLibrary(ctypes.util.find_library("X11"))
X.XOpenDisplay.restype = C.c_void_p
X.XDefaultRootWindow.restype = C.c_ulong
X.XInternAtom.restype = C.c_ulong
X.XStringToKeysym.restype = C.c_ulong
X.XKeysymToKeycode.restype = C.c_ubyte
X.XKeycodeToKeysym.restype = C.c_ulong
X.XGetImage.restype = C.c_void_p
for f, args in {
    "XDefaultRootWindow": [C.c_void_p], "XInternAtom": [C.c_void_p, C.c_char_p, C.c_int],
    "XStringToKeysym": [C.c_char_p], "XKeysymToKeycode": [C.c_void_p, C.c_ulong],
    "XKeycodeToKeysym": [C.c_void_p, C.c_ubyte, C.c_int], "XFlush": [C.c_void_p], "XSync": [C.c_void_p, C.c_int],
}.items():
    getattr(X, f).argtypes = args


class XImage(C.Structure):
    _fields_ = [("width", C.c_int), ("height", C.c_int), ("xoffset", C.c_int), ("format", C.c_int),
                ("data", C.POINTER(C.c_ubyte)), ("byte_order", C.c_int), ("bitmap_unit", C.c_int),
                ("bitmap_bit_order", C.c_int), ("bitmap_pad", C.c_int), ("depth", C.c_int),
                ("bytes_per_line", C.c_int), ("bits_per_pixel", C.c_int)]


class Attrs(C.Structure):
    _fields_ = [("x", C.c_int), ("y", C.c_int), ("width", C.c_int), ("height", C.c_int)] + [("_pad", C.c_byte * 256)]


d = X.XOpenDisplay(None)
root = X.XDefaultRootWindow(d)

def children(w):
    r, p, kids, n = C.c_ulong(), C.c_ulong(), C.POINTER(C.c_ulong)(), C.c_uint()
    X.XQueryTree(C.c_void_p(d), C.c_ulong(w), C.byref(r), C.byref(p), C.byref(kids), C.byref(n))
    return [kids[i] for i in range(n.value)]

def pid_of(w):
    atom = X.XInternAtom(d, b"_NET_WM_PID", 1)
    t, fmt, n, after, prop = C.c_ulong(), C.c_int(), C.c_ulong(), C.c_ulong(), C.POINTER(C.c_ubyte)()
    X.XGetWindowProperty(C.c_void_p(d), C.c_ulong(w), C.c_ulong(atom), 0, 1, 0, 0, C.byref(t), C.byref(fmt),
                         C.byref(n), C.byref(after), C.byref(prop))
    return C.cast(prop, C.POINTER(C.c_uint32))[0] if n.value else None

def find_window(pid, timeout=10):
    end = time.time() + timeout
    while time.time() < end:
        stack = [root]
        while stack:
            w = stack.pop()
            if pid_of(w) == pid:
                return w
            stack.extend(children(w))
        time.sleep(0.1)
    raise SystemExit("janela do my-gui não apareceu")

def geometry(w):
    a = Attrs()
    X.XGetWindowAttributes(C.c_void_p(d), C.c_ulong(w), C.byref(a))
    return a.width, a.height

def shot(w, path):
    width, height = geometry(w)
    X.XGetImage.argtypes = [C.c_void_p, C.c_ulong, C.c_int, C.c_int, C.c_uint, C.c_uint, C.c_ulong, C.c_int]
    img = C.cast(X.XGetImage(d, w, 0, 0, width, height, 0xFFFFFFFF, 2), C.POINTER(XImage)).contents
    raw = C.string_at(img.data, img.bytes_per_line * height)
    Image.frombuffer("RGB", (width, height), raw, "raw", "BGRX", img.bytes_per_line, 1).save(path)

def main():
    binary, out = sys.argv[1], sys.argv[2]
    theme = sys.argv[3] if len(sys.argv) > 3 else "light"
    os.makedirs(out, exist_ok=True)
    env = {k: v for k, v in os.environ.items() if k != "WAYLAND_DISPLAY"}
    env["MYGUI_THEME"] = theme
    scenes = os.environ.get("MYGUI_SCENES") or os.path.join(os.path.dirname(__file__), "scenes.json")
    for scene in json.load(open(scenes)):
        env["MYGUI_SCRIPT"] = json.dumps(scene["steps"])
        app = subprocess.Popen([binary], env=env, stdout=subprocess.PIPE, stderr=open(os.environ.get("MYGUI_STDERR", os.devnull), "a"), text=True)
        try:
            w = find_window(app.pid)
            for line in app.stdout:
                if line.strip() == "pronto":
                    break
            path = os.path.join(out, f"{scene['name']}-{theme}.png")
            shot(w, path)
            print(path)
        finally:
            app.terminate()
            app.wait()


main()
