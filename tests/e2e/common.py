"""What the browser tests share: `Env` (the server and chromedriver they
run against) and the helpers several tests use. suite.py re-exports what
the other entry points (cross_client.py, drawings.py, …) import from it."""
import json, os, shutil, socket, sqlite3, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


ADMIN = "ada"
# Another administrator, for a test after the one that made ADMIN's keys
# (a second browser can't sign up as the same person).
ADMIN2 = "otto"
# And a third, for the limits per person.
ADMIN3 = "uma"


class Env:
    def __init__(self, server, web):
        self.server_bin, self.web = os.path.abspath(server), os.path.abspath(web)
        self.data = tempfile.mkdtemp(prefix="notekpr-e2e-")
        self.port, self.wd_port = free_port(), free_port()
        self.url = f"http://localhost:{self.port}/"
        os.environ["NOTEKPR_URL"] = self.url
        os.environ["NOTEKPR_WEBDRIVER"] = f"http://127.0.0.1:{self.wd_port}"
        self.server = None
        self.driver = subprocess.Popen([shutil.which("chromedriver") or "chromedriver", f"--port={self.wd_port}"],
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.start_server()
        time.sleep(1)

    def start_server(self):
        log = open(os.path.join(self.data, "server.log"), "a")
        # ADMIN, ADMIN2 and ADMIN3 are administrators whichever test signs in first.
        self.server = subprocess.Popen([self.server_bin, "--dev-mode", "--web-dir", self.web, "--data-dir", self.data,
                                        "--listen", f"127.0.0.1:{self.port}", "--public-url", self.url[:-1],
                                        "--admin", f"dev:{ADMIN},dev:{ADMIN2},dev:{ADMIN3}"],
                                       stdout=log, stderr=log)
        for _ in range(100):
            try:
                socket.create_connection(("127.0.0.1", self.port), timeout=0.2).close()
                return
            except OSError:
                time.sleep(0.1)
        raise RuntimeError("server did not start")

    def stop_server(self):
        """Stop it as an update does (SIGTERM): it tells clients it's restarting."""
        if self.server:
            self.server.terminate()
            self.server.wait(10)
            self.server = None

    def kill_server(self):
        """Kill it without a word (SIGKILL), as a crash would."""
        if self.server:
            self.server.kill()
            self.server.wait(10)
            self.server = None

    def close(self):
        self.stop_server()
        self.driver.terminate()
        shutil.rmtree(self.data, ignore_errors=True)


import wd  # noqa: E402  (after env vars are set)
from wd import KEYS  # noqa: E402


def uniq(prefix):
    return f"{prefix}{int(time.time() * 1000) % 10_000_000}"


def check(cond, msg):
    if not cond:
        raise AssertionError(msg)
    print(f"    ✓ {msg}")


def severe_logs(*browsers):
    out = []
    for b in browsers:
        for l in b.logs() or []:
            m = l.get("message", "")
            # Requests cut off on purpose (set_offline, a stopped server, or
            # one killed while answering) aren't errors.
            expected = ("WebSocket connection", "ERR_CONNECTION_REFUSED", "ERR_INTERNET_DISCONNECTED",
                        "ERR_EMPTY_RESPONSE")
            # Settings saved meanwhile by another of the person's apps (the
            # CLI keeps its post-quantum pins there too): the app merges
            # them and saves again (protocol.md §4, `expected_version`).
            settings_saved_elsewhere = "/api/v1/me/prefs" in m and "409" in m
            if (
                l.get("level") == "SEVERE"
                and not any(e in m for e in expected)
                and not settings_saved_elsewhere
            ):
                out.append(m[:300])
    for m in out:
        print(f"    ! browser: {m}")
    return out


def new_note(b, title, body):
    b.click(".sb-actions .btn.primary")
    b.find(".note-title", 10)
    time.sleep(0.4)
    b.keys(title + KEYS["enter"])
    time.sleep(0.4)
    b.keys(body)
    time.sleep(0.6)


def new_vault(b, name):
    """Make a vault named `name` from the vault menu. (What comes next waits
    for it, or for the server's refusal.)"""
    b.click(".vault-btn")
    b.click_el(b.find_text(".vault-menu button", "New vault"))
    b.type(".modal input", name)
    b.click(".modal button[type=submit]")


CARET_TO_END = "const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();"


def caret_to_end(b):
    """Focus the open note's editor, with the caret at its end."""
    b.js(CARET_TO_END)


PASTE = "const dt = new DataTransfer(); dt.setData('text/plain', arguments[0]); document.querySelector('.ed').dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));"


def paste(b, text):
    """Paste `text` into the open note's editor, as from the clipboard."""
    b.js(PASTE, text)


def address(user):
    """A development login's e-mail address (what invites them)."""
    return f"{user}@example.com"


def accept_invitation(b):
    """In browser `b`: accept the invitation its banner shows."""
    b.find(".invitation-banner .accept-invitation", 20)
    b.click(".invitation-banner .accept-invitation")


def cli_accepts(cli):
    """What accepts invitations for someone on the command line: `cli` runs
    the CLI as them."""
    def accept():
        r = cli("--json", "invitations", "list")
        for i in json.loads(r.stdout or "{}").get("received", []):
            if not i.get("accepted"):
                cli("invitations", "accept", i["id"])
    return accept


def share(owner, vault_btn_css, user, role="editor", by=None):
    """Invite `user` by their address from the vault's sharing dialog. `by`
    accepts it — their browser, or a function (`cli_accepts`) — and the
    owner's app adds them; without it, the invitation waits."""
    owner.click(vault_btn_css)
    invite(owner, user, role, by)
    owner.chord(KEYS["escape"])


def invite(owner, user, role="editor", by=None):
    """`share`, in a sharing dialog open already (the vault's or a note's)."""
    owner.js("const i = document.querySelector('.share-add input'); i.value = ''; i.dispatchEvent(new Event('input', {bubbles: true}))")
    owner.type(".share-add input", address(user))
    owner.find(".invite-address", 10)
    if role != "editor":
        owner.js("const s=document.querySelector('.share-add select'); s.value=arguments[0]; s.dispatchEvent(new Event('change'))", role)
    owner.click(".invite-address .btn.primary")
    owner.wait("return Array.from(document.querySelectorAll('.invited .person .grow > div:first-child')).some(d => d.textContent === %s)"
               % json.dumps(address(user)), 10, f"{user} is invited")
    if by is not None:
        by() if callable(by) else accept_invitation(by)
        owner.find_text(".people .person", user.capitalize(), 30)
        owner.wait("return !document.querySelector('.invited .person')", 10, "the invitation ends once they're in")


# Keep what the page downloads (name and bytes, base64) in `__download`.
CAPTURE_DOWNLOADS = """
window.__downloads = []; window.__download = null;
// (The page's policy doesn't let it fetch blob: URLs; the blob is read instead.)
const blobs = new Map();
const create = URL.createObjectURL;
URL.createObjectURL = function (b) { const u = create.call(URL, b); blobs.set(u, b); return u; };
const click = HTMLAnchorElement.prototype.click;
HTMLAnchorElement.prototype.click = function () {
  if (!this.download) return click.call(this);
  const name = this.download;
  window.__downloads.push(name);
  blobs.get(this.href).arrayBuffer().then(b => {
    let s = '';
    new Uint8Array(b).forEach(c => s += String.fromCharCode(c));
    window.__download = [name, btoa(s)];
  });
};
"""


TO_ACCOUNT_SETTINGS = "history.pushState(null, '', '/settings/account'); dispatchEvent(new PopStateEvent('popstate'));"


API_GET = """
window.__api = undefined;
fetch('/api/v1' + arguments[0], {headers: {Authorization: 'Bearer ' + sessionStorage.getItem('notekpr.token')}})
  .then(r => r.ok ? r.json() : null).then(j => { window.__api = j; }, () => { window.__api = null; });
"""


API_DELETE = """
window.__api = undefined;
fetch('/api/v1' + arguments[0], {method: 'DELETE', headers: {Authorization: 'Bearer ' + sessionStorage.getItem('notekpr.token')}})
  .then(r => { window.__api = r.status; }, () => { window.__api = 0; });
"""


API_PATCH = """
window.__api = undefined;
fetch('/api/v1' + arguments[0], {method: 'PATCH', body: JSON.stringify(arguments[1]),
  headers: {'Content-Type': 'application/json', Authorization: 'Bearer ' + sessionStorage.getItem('notekpr.token')}})
  .then(r => { window.__api = r.status; }, () => { window.__api = 0; });
"""


def api_patch(b, path, body):
    """PATCH an API path with the browser's session; the status (0 on error)."""
    b.js(API_PATCH, path, body)
    b.wait("return window.__api !== undefined", 10, "API answer")
    return b.js("return window.__api")


def api_delete(b, path):
    """DELETE an API path with the browser's session; the status (0 on error)."""
    b.js(API_DELETE, path)
    b.wait("return window.__api !== undefined", 10, "API answer")
    return b.js("return window.__api")


def cdp(b, cmd, params=None):
    """A Chrome DevTools command, through ChromeDriver."""
    return wd.req("POST", b.p("/goog/cdp/execute"), {"cmd": cmd, "params": params or {}})


# Keeps the page's WebSockets in window.__sockets (installed before it loads),
# so a test can drop them as a lost connection would.
TRACK_SOCKETS = """
(() => {
  const W = window.WebSocket;
  window.__sockets = [];
  window.WebSocket = class extends W {
    constructor(...a) { super(...a); window.__sockets.push(this); }
  };
})();
"""


def api_get(b, path):
    """GET an API path with the browser's session (parsed JSON, None on error)."""
    b.js(API_GET, path)
    b.wait("return window.__api !== undefined", 10, "API answer")
    return b.js("return window.__api")


IDB_READ = """
window.__idb = null;
const r = indexedDB.open('notekpr');
r.onsuccess = () => {
  const db = r.result;
  const st = db.transaction('cache').objectStore('cache');
  const k = st.getAllKeys(), v = st.getAll();
  v.onsuccess = () => {
    window.__idb = {keys: k.result, text: v.result.map(x => new TextDecoder('latin1').decode(x)).join('')};
    db.close();
  };
};
"""


def local_copy(b):
    """Keys and (latin1) contents of the browser's IndexedDB vault copies."""
    b.js(IDB_READ)
    b.wait("return window.__idb !== null", 10, "reading IndexedDB")
    return b.js("return window.__idb")


def png_file(path, w, h):
    """Write a w×h RGB gradient PNG (stdlib only)."""
    import struct, zlib
    raw = b"".join(b"\x00" + bytes(v for x in range(w) for v in (x * 255 // w, y * 255 // h, 128)) for y in range(h))
    def chunk(t, d):
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)
    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
                + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))


def server_db(env, sql, *args):
    """Run SQL on the test server's database, as a compromised server would
    change it (rows of a SELECT are returned)."""
    db = sqlite3.connect(os.path.join(env.data, "notekpr.db"), timeout=10)
    try:
        rows = db.execute(sql, args).fetchall()
        db.commit()
        return rows
    finally:
        db.close()


# Select `text` (its first occurrence) in the open note's editor, or in
# the element given second (e.g. the reading view).
SELECT_TEXT = """
const ed = document.querySelector(arguments[1] || '.ed');
const w = document.createTreeWalker(ed, NodeFilter.SHOW_TEXT);
let n;
while ((n = w.nextNode())) {
  const i = n.data.indexOf(arguments[0]);
  if (i >= 0) {
    const r = document.createRange();
    r.setStart(n, i);
    r.setEnd(n, i + arguments[0].length);
    const s = getSelection();
    s.removeAllRanges();
    s.addRange(r);
    return true;
  }
}
return false;
"""
