"""Real mouse clicks on a private Herdr window (SHPR-83).

The window has no pointer driver, so a click is made the way a person makes it: a CGEvent mouse
move + down + up at the place where the control is drawn. Where it is drawn is read from
`herdr-app shot` with macOS Vision's OCR (the word on the control), so nothing here knows a mod's
layout. Safety: `click` refuses unless the topmost window under the point is the private window's
(by its pid), so a covered or moved window never sends a click to the person's own apps.

Helpers are small Swift programs compiled once into a tools folder (`tools(dir)`).
"""
import os
import re
import time
import subprocess

SWIFT_CLICK = r'''
import Cocoa
let a = CommandLine.arguments
if a.count >= 3 && a[2] == "--activate", let pid = Int32(a[1]) {
  // Brings the private window's app to the front (and its Space), so its window is on screen to click.
  let ok = NSRunningApplication(processIdentifier: pid)?.activate(options: [.activateIgnoringOtherApps]) ?? false
  print("activated \(ok)"); exit(0)
}
guard a.count >= 4, let pid = Int32(a[1]), let rx = Double(a[2]), let ry = Double(a[3]) else { print("usage"); exit(2) }
// Bounds come from every window of the pid, on this Space or not: an event posted to the pid
// reaches only that process, so a window on another Space (or behind a full-screen app) is still clickable.
let toPidMode = a.count >= 5 && a[4] == "--topid"
func biggest(_ l: [[String:Any]]) -> (Double, Double, Double, Double)? {
  var best: (Double, Double, Double, Double)? = nil
  for w in l where (w[kCGWindowOwnerPID as String] as! Int32) == pid && (w[kCGWindowLayer as String] as! Int) == 0 {
    let b = w[kCGWindowBounds as String] as! [String:Any]
    let r = (b["X"] as! Double, b["Y"] as! Double, b["Width"] as! Double, b["Height"] as! Double)
    if r.2 < 200 || r.3 < 200 { continue }
    if best == nil || r.2*r.3 > best!.2*best!.3 { best = r }
  }
  return best
}
// The window on screen when it is; else (another Space, behind a full-screen app) its last known bounds:
// an event posted to the pid reaches only that process, so it is still safe to click.
let l = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as! [[String:Any]]
var best = biggest(l)
if best == nil { best = biggest(CGWindowListCopyWindowInfo([.optionAll], kCGNullWindowID) as! [[String:Any]]) }
guard let win = best else { print("no window for pid"); exit(3) }
if a.count >= 5 && a[4] == "--bounds" { print("\(win.0) \(win.1) \(win.2) \(win.3)"); exit(0) }
let x = win.0 + rx, y = win.1 + ry
for w in l where !toPidMode {
  let b = w[kCGWindowBounds as String] as! [String:Any]
  let bx = b["X"] as! Double, by = b["Y"] as! Double, bw = b["Width"] as! Double, bh = b["Height"] as! Double
  if x >= bx && x < bx+bw && y >= by && y < by+bh && (w[kCGWindowLayer as String] as! Int) == 0 {
    if (w[kCGWindowOwnerPID as String] as! Int32) != pid { print("refuse: topmost at point is pid \(w[kCGWindowOwnerPID as String]!)"); exit(4) }
    break
  }
}
let p = CGPoint(x: x, y: y)
let withCmd = ProcessInfo.processInfo.environment["RC_CMD"] == "1"
let toPid = a.count >= 5 && a[4] == "--topid"
let saved = CGEvent(source: nil)?.location ?? p
func post(_ t: CGEventType) { let e = CGEvent(mouseEventSource: nil, mouseType: t, mouseCursorPosition: p, mouseButton: .left)!; if withCmd { e.flags = .maskCommand }; if toPid { e.postToPid(pid) } else { e.post(tap: .cghidEventTap) }; usleep(80000) }
post(.mouseMoved); post(.leftMouseDown); post(.leftMouseUp)
if !toPid { CGWarpMouseCursorPosition(saved) }
print("clicked \(x),\(y)")
'''

SWIFT_OCR = r'''
import Vision
import Cocoa
let a = CommandLine.arguments
let img = NSImage(contentsOfFile: a[1])!
var r = CGRect(x:0,y:0,width:img.size.width,height:img.size.height)
let cg = img.cgImage(forProposedRect: &r, context: nil, hints: nil)!
let W = Double(cg.width), H = Double(cg.height)
let req = VNRecognizeTextRequest()
req.recognitionLevel = .accurate
req.usesLanguageCorrection = false
try VNImageRequestHandler(cgImage: cg).perform([req])
print("size \(Int(W)) \(Int(H))")
for o in req.results ?? [] {
  guard let c = o.topCandidates(1).first else { continue }
  let s = c.string
  var idx = s.startIndex
  for word in s.split(separator: " ", omittingEmptySubsequences: true) {
    let rg = s.range(of: String(word), range: idx..<s.endIndex)!
    idx = rg.upperBound
    if let wb = try? c.boundingBox(for: rg) {
      let bb = wb.boundingBox
      print("\(Int(bb.minX*W)) \(Int((1-bb.maxY)*H)) \(Int(bb.width*W)) \(Int(bb.height*H)) \(word)")
    }
  }
}
'''

SWIFT_TYPE = r'''
import Cocoa
let a = CommandLine.arguments
guard a.count >= 3, let pid = Int32(a[1]) else { print("usage"); exit(2) }
// Keystrokes posted to the private window's own process only, so no other app can receive them.
for ch in a[2] {
  if ch == "\n" {
    for down in [true, false] { let e = CGEvent(keyboardEventSource: nil, virtualKey: 36, keyDown: down)!; e.postToPid(pid); usleep(40000) }
    continue
  }
  let u = Array(String(ch).utf16)
  for down in [true, false] {
    let e = CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: down)!
    e.keyboardSetUnicodeString(stringLength: u.count, unicodeString: u)
    e.postToPid(pid); usleep(40000)
  }
}
print("typed")
'''

_tools = {}


def tools(folder):
    """Compiles the two helpers once into `folder`."""
    if _tools:
        return _tools
    os.makedirs(folder, exist_ok=True)
    for name, src in (("click", SWIFT_CLICK), ("ocr", SWIFT_OCR), ("type", SWIFT_TYPE)):
        path = f"{folder}/{name}"
        if not os.path.exists(path):
            open(f"{path}.swift", "w").write(src)
            subprocess.run(["swiftc", "-O", "-o", path, f"{path}.swift"], capture_output=True, check=True)
        _tools[name] = path
    return _tools


def window_pid(root_pid):
    """The pid that owns the private window: the launched process or one of its descendants."""
    out = subprocess.run(["ps", "-axo", "pid,ppid"], capture_output=True, text=True).stdout
    kids = {}
    for ln in out.splitlines()[1:]:
        p, pp = ln.split()
        kids.setdefault(int(pp), []).append(int(p))
    seen, todo = [], [root_pid]
    while todo:
        p = todo.pop()
        seen.append(p)
        todo += kids.get(p, [])
    return seen


def words(shot_path):
    """[(x, y, w, h, text)] in the shot's pixels, and the shot's size."""
    out = subprocess.run([_tools["ocr"], shot_path], capture_output=True, text=True).stdout.splitlines()
    size = tuple(int(v) for v in out[0].split()[1:3])
    got = []
    for ln in out[1:]:
        m = re.match(r"(\d+) (\d+) (\d+) (\d+) (.*)", ln)
        if m:
            got.append((int(m[1]), int(m[2]), int(m[3]), int(m[4]), m[5]))
    return got, size


def find(shot_path, text, row_of=None, nth=0, region=None):
    """The centre (px) of the `nth` word `text`. `row_of`: only on the same text line as that other word
    (a task id, say). `region`: (x0, y0, x1, y1) in px to look in."""
    ws, _ = words(shot_path)
    hits = [w for w in ws if w[4].strip(".,:").lower() == text.lower()]
    if region:
        hits = [w for w in hits if region[0] <= w[0] <= region[2] and region[1] <= w[1] <= region[3]]
    if row_of:
        rows = [w for w in ws if w[4].strip(".,:") == row_of]
        hits = [w for w in hits if any(abs((w[1] + w[3] / 2) - (r[1] + r[3] / 2)) < 40 for r in rows)]
    hits.sort(key=lambda w: (w[1], w[0]))
    if not hits or (nth >= 0 and len(hits) <= nth):
        return None
    w = hits[nth]
    return (w[0] + w[2] / 2, w[1] + w[3] / 2)


def click_px(pids, px, size, log=print, mode="--topid", waits=6, cmd=False):
    """Clicks at a shot's pixel (px) in the window owned by one of `pids` (retrying while the window is not on screen)."""
    last = ""
    for attempt in range(waits):
        for pid in pids:
            b = subprocess.run([_tools["click"], str(pid), "0", "0", "--bounds"], capture_output=True, text=True).stdout.split()
            try:
                ww, wh = float(b[2]), float(b[3])
            except (ValueError, IndexError):
                # Not on screen (another Space, or covered by a full-screen app): bring the private Herdr forward.
                a = subprocess.run([_tools["click"], str(pid), "--activate"], capture_output=True, text=True).stdout.strip()
                log(f"  window of pid {pid} not on screen: {a}")
                time.sleep(1.5)
                continue
            sx, sy = ww / size[0], wh / size[1]
            # A window of a background app takes its first click as "focus me": bring it forward first.
            subprocess.run([_tools["click"], str(pid), "--activate"], capture_output=True, text=True)
            time.sleep(0.4)
            r = subprocess.run([_tools["click"], str(pid), f"{px[0] * sx:.1f}", f"{px[1] * sy:.1f}", mode], capture_output=True, text=True, env={**os.environ, "RC_CMD": "1" if cmd else "0"})
            last = (r.stdout + r.stderr).strip()
            log(f"  click pid {pid} px {px[0]:.0f},{px[1]:.0f} -> {last}")
            if r.returncode == 0:
                return True
            if "refuse" in last:
                return False
        time.sleep(2)
    log(f"  click not sent: {last or 'no window on screen for the private Herdr'}")
    return False


def type_text(pids, text, log=print):
    """Types `text` into the private window (keystrokes posted to its own pid; "\n" is Return)."""
    for pid in pids:
        b = subprocess.run([_tools["click"], str(pid), "0", "0", "--bounds"], capture_output=True, text=True).stdout.split()
        if len(b) < 4:
            continue
        r = subprocess.run([_tools["type"], str(pid), text], capture_output=True, text=True)
        log(f"  typed {len(text)} characters into pid {pid}: {(r.stdout + r.stderr).strip()}")
        return r.returncode == 0
    log("  nothing typed: no window on screen")
    return False
