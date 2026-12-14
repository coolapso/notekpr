"""Browser tests: accounts, devices and keys — signing up, approving a
device, the recovery key, deleting an account, the signed membership log,
post-quantum keys and signatures. suite.py runs them (TESTS)."""
import base64, time

from common import (
    uniq, check, severe_logs, new_note, invite, TO_ACCOUNT_SETTINGS, cdp, TRACK_SOCKETS, api_get,
    server_db,
)
from wd import Browser, KEYS, signup


def test_onboarding(env):
    b = Browser()
    try:
        # A reload on the recovery-key screen shows the same key again.
        b.go(env.url)
        b.find(".dev-box input", 20)
        b.type(".dev-box input", uniq("eve"))
        b.click(".dev-box button[type=submit]")
        b.click_el(b.find_text(".auth-card button", "Create my keys", 15))
        key = b.find_text(".recovery-key", "-", 15) and b.js("return document.querySelector('.recovery-key').textContent")
        b.go(env.url)
        b.wait("return document.querySelector('.recovery-key') && document.querySelector('.recovery-key').textContent === %r" % key, 20,
               "the recovery key after a reload")
        check(True, "a reload before the recovery key is confirmed shows it again")
        b.click(".check input")
        b.click_el(b.find_text(".auth-card button", "Continue"))
        b.find(".ed .ln", 20)
        b.go(env.url)
        b.find(".ed .ln", 20)
        check(not b.js("return !!document.querySelector('.recovery-key')"), "once confirmed it isn't shown again")
        b.close()
        b = Browser()
        # As on a deployed server: the quick notes, made at the same time,
        # don't keep the first vault from being made.
        b.latency(80)
        signup(b, uniq("ada"))
        check(b.js("return document.querySelector('.note-title').value") == "Welcome", "welcome note is created and opened")
        check(b.find_text(".sb-drawings", "Drawings", 5), "the first vault is there, with its drawings")
        check(b.js("return document.querySelectorAll('.ed .ln').length") > 5, "live editor renders the note")
        time.sleep(1)
        b.go(env.url)
        try:
            b.find(".ed .ln", 20)
        except Exception:
            b.shot("onboarding-reload-fail")
            print("DEBUG url", b.js("return location.href"), "body", b.js("return document.body.innerText.slice(0,300)"))
            for l in b.logs() or []:
                print("DEBUG LOG", l.get("level"), l.get("message")[:300])
            raise
        check(True, "reload restores session and unlocks with the device key")
        b.shot("onboarding")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_devices_and_recovery(env):
    name = uniq("dora")
    a, b2, b3 = Browser(), Browser(), Browser()
    try:
        signup(a, name)
        b2.go(env.url)
        b2.find(".dev-box input", 20)
        b2.type(".dev-box input", name)
        b2.click(".dev-box button[type=submit]")
        b2.click_el(b2.find_text(".auth-card button", "Approve from another device", 15))
        b2.find(".verify-code", 10)
        code_new = b2.text(".verify-code")
        a.find(".device-banner", 15)
        a.js("document.querySelector('.main').scrollTop = 600")
        time.sleep(0.3)
        seen = a.js("""const r = document.querySelector('.device-banner').getBoundingClientRect();
            return [r.top >= 0 && r.bottom <= innerHeight, document.title];""")
        check(seen == [True, "(1) notekpr"], f"the waiting device stays in view, and in the tab's title ({seen})")
        a.click_el(a.find(".device-banner .btn", 15))
        a.wait(f"return (document.querySelector('.modal .verify-code')||{{}}).textContent == '{code_new}'", 10, "matching code in approval dialog")
        check(True, "both devices show the same verification code")
        a.click_el(a.find_text(".modal button", "approve"))
        a.wait("return !document.querySelector('.device-banner') && document.title == 'notekpr'", 10, "the banner and the count go")
        b2.find_text(".card", "My notes", 20)
        b2.click_el(b2.find_text(".card", "My notes"))
        b2.click_el(b2.find_text(".note-card", "Welcome", 15))
        b2.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('Work together')", 15, "device 2 decrypts")
        check(True, "approved device decrypts existing notes")
        a.go(env.url + "settings/security")
        a.find_text(".settings-body button", "Create a new recovery key", 15)
        a.click_el(a.find_text(".settings-body button", "Create a new recovery key"))
        a.answer()
        a.find(".recovery-key", 10)
        rk = a.text(".recovery-key")
        b3.go(env.url)
        b3.find(".dev-box input", 20)
        b3.type(".dev-box input", name)
        b3.click(".dev-box button[type=submit]")
        b3.click_el(b3.find_text(".auth-card button", "Use my recovery key", 15))
        b3.type(".auth-card textarea", rk.lower().replace("-", " "))
        b3.click_el(b3.find_text(".auth-card button", "Unlock with recovery key"))
        b3.find_text(".card", "My notes", 20)
        check(True, "new device recovers with the (rotated) recovery key")
        a.go(env.url + "settings/devices")
        a.find(".settings-body .list-row", 10)
        time.sleep(0.8)
        check(a.js("return document.querySelectorAll('.settings-body .list .list-row').length") == 3, "three devices are listed")
        # "Forget this browser" signs out, removes the device and deletes its key locally.
        b3.go(env.url + "settings/devices")
        forget = b3.find_text(".settings-body .list-row button", "Forget this browser", 15)
        b3.click_el(forget)
        asked = b3.answer()
        check("Forget this browser?" in asked and "recovery key" in asked, "forgetting the browser asks first, in the app's own dialog")
        b3.find(".dev-box input", 15)
        # (The sign-in page shows once signed out; the keys go right after,
        # once the offline data is cleared.)
        b3.wait("return Object.keys(localStorage).filter(k => k.startsWith('notekpr.device.') || k.startsWith('notekpr.pending.') || k.startsWith('notekpr.newkeys.') || k.startsWith('notekpr.head.')).length === 0",
                15, "the device key and sync data to be deleted")
        check(True, "forgetting the browser deletes its device key and sync data")
        b3.type(".dev-box input", name)
        b3.click(".dev-box button[type=submit]")
        b3.find_text(".auth-card button", "Approve from another device", 15)
        check(True, "signing in again needs approval or the recovery key")
        a.go(env.url + "settings/devices")
        a.find(".settings-body .list-row", 10)
        time.sleep(0.8)
        check(a.js("return document.querySelectorAll('.settings-body .list .list-row').length") == 2, "the forgotten browser is removed from the devices")
        check(not severe_logs(a, b2, b3), "no browser errors")
    finally:
        for x in (a, b2, b3):
            x.close()


def test_delete_account(env):
    """Deleting one's account: what goes is said first; signing in again
    starts a new, empty account."""
    b = Browser()
    try:
        name = uniq("del")
        signup(b, name)
        new_note(b, "Last words", "goodbye")
        b.js(TO_ACCOUNT_SETTINGS)
        b.click(".delete-account")
        b.find(".delete-what", 10)
        check("My notes" in b.js("return document.querySelector('.delete-what').textContent"), "the dialog says which vaults go")
        check(b.js("return document.querySelector('.delete-account-now').disabled"), "nothing goes before \"delete\" is typed")
        b.type(".delete-confirm", "delete")
        b.shot("delete-account")
        b.click(".delete-account-now")
        b.find(".dev-box input", 15)
        check("Your account was deleted" in b.js("return document.body.innerText"), "then it is signed out, saying so")
        b.type(".dev-box input", name)
        b.click(".dev-box button[type=submit]")
        b.find_text(".auth-card button", "Create my keys", 15)
        check(True, "signing in again starts a new account")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


# Answers the app's requests for vaults' membership logs while localStorage
# has `test.failLogs` (installed before the app starts): `1` with 503, a
# server that won't give them; `empty` with no entries, a server passing
# the vault off as one from before logs.
FAILING_LOGS = """
const f = window.fetch;
window.fetch = (r, o) => {
  const url = new URL(String(r.url || r), location.href);
  const get = !(r instanceof Request) || r.method === 'GET';
  const mode = localStorage.getItem('test.failLogs');
  if (get && mode && /\\/vaults\\/[^/]+\\/log$/.test(url.pathname)) {
    return Promise.resolve(mode === 'empty'
      ? new Response('{"entries": []}', {status: 200, headers: {'content-type': 'application/json'}})
      : new Response('', {status: 503}));
  }
  return f(r, o);
};
"""


def test_membership_log_withheld(env):
    """Vault keys are used only once they check out against the vault's
    membership log: when the server won't give the log, a vault the page
    hasn't opened yet waits, locked, instead of opening with whatever keys
    the server handed out. Nor does a browser that never saw the log take
    the vault for one without: our other apps saw it (synced settings)."""
    b = Browser()
    pending = "return Object.keys(localStorage).filter(k => k.startsWith('notekpr.pending.') && localStorage.getItem(k) !== '[]').length"
    try:
        cdp(b, "Page.addScriptToEvaluateOnNewDocument", {"source": FAILING_LOGS})
        signup(b, uniq("lena"))
        new_note(b, "Checked", "keys the log vouches for")
        b.wait(pending + " === 0", 20, "the note is synced")
        vid = b.js("return location.pathname").split("/")[2]
        log = api_get(b, f"/vaults/{vid}/log")["entries"]
        check(log[0]["body"]["kind"] == "create" and log[1]["body"] == {"kind": "require_signed", "from_seq": 0},
              "a new vault requires signed changes from its start (no position is exempt)")
        b.js("localStorage.setItem('test.failLogs', '1'); location.href = location.origin + '/'")
        b.wait("return Array.from(document.querySelectorAll('.card')).some(c => c.textContent.includes(\"can't be checked right now\"))",
               30, "the vault's card says why it is locked")
        card = b.js("return Array.from(document.querySelectorAll('.card')).find(c => c.textContent.includes(\"can't be checked\")).textContent")
        check("Locked vault" in card, "without its log, the vault isn't opened (its name stays unread)")
        check(not b.js("return Array.from(document.querySelectorAll('.tree-item')).some(e => e.textContent.includes('Checked'))"),
              "nor are its notes shown")
        b.js("localStorage.removeItem('test.failLogs'); location.reload()")
        b.find_text(".tree-item", "Checked", 30)
        check(True, "with its log back, the vault opens")
        # As a browser that never opened it (but has our synced settings).
        time.sleep(3)  # the settings, with where the log stands, are saved
        b.js("""Object.keys(localStorage).filter(k => k.startsWith('notekpr.logseen.')).forEach(k => localStorage.removeItem(k));
                localStorage.setItem('test.failLogs', 'empty'); location.href = location.origin + '/'""")
        b.wait("return Array.from(document.querySelectorAll('.card')).some(c => c.textContent.includes(\"membership history doesn't check out\"))",
               30, "shown without its log, the vault is refused")
        check(not b.js("return Array.from(document.querySelectorAll('.tree-item')).some(e => e.textContent.includes('Checked'))"),
              "shown without its log, the vault isn't opened: the synced settings say it had one")
        b.js("localStorage.removeItem('test.failLogs'); location.reload()")
        b.find_text(".tree-item", "Checked", 30)
        check(True, "with its log back, it opens again")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


# As a server that doesn't store a new vault's requirement for signed
# changes from its start (or an older one), then says the vault has got
# further than it has.
UNSIGNED_START = """
const f = window.fetch;
let stripped = 0;
window.fetch = async (r, o) => {
  if (r instanceof Request && r.method === 'POST' && new URL(r.url).pathname === '/api/v1/vaults') {
    const body = JSON.parse(await r.clone().text());
    if (body.signed_from_start) {
      delete body.signed_from_start;
      stripped = Date.now();
      r = new Request(r, {body: JSON.stringify(body)});
    }
  }
  const res = await f(r, o);
  const url = new URL(String(r.url || r), location.href);
  const get = !(r instanceof Request) || r.method === 'GET';
  if (get && res.ok && Date.now() - stripped < 10000 && /^\/api\/v1\/vaults\/[^/]+$/.test(url.pathname)) {
    const info = await res.json();
    info.head_seq = 7;
    return new Response(JSON.stringify(info), {status: res.status, headers: res.headers});
  }
  return res;
};
"""


def test_new_vault_signed_from_its_start(env):
    """A new vault requires signed changes from its start even when the
    server doesn't store that with it: the app requires it itself, from the
    start, not from where the server says the vault has got to."""
    b = Browser()
    try:
        cdp(b, "Page.addScriptToEvaluateOnNewDocument", {"source": UNSIGNED_START})
        signup(b, uniq("ines"))
        me = api_get(b, "/me")["user"]["id"]
        b.wait("return !!document.querySelector('.tree-item, .ed')", 20, "the first vault is open")
        cut_offs = []
        for _ in range(50):
            cut_offs = server_db(env, "SELECT signed_from FROM vaults WHERE owner_id = ?", me)
            if cut_offs and all(c[0] is not None for c in cut_offs):
                break
            time.sleep(0.2)
        check(cut_offs and all(c[0] == 0 for c in cut_offs),
              f"every new vault requires signed changes from its start ({cut_offs})")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


# Pretend the server doesn't take post-quantum keys (an app from before
# #77): the app's `/info` comes without `kem_suites` (until the test sets
# window.__showKem, as an update of the server would).
HIDE_KEM_SUITES = """
(() => {
  const f = window.fetch;
  window.fetch = async (...args) => {
    const r = await f(...args);
    const url = typeof args[0] === 'string' ? args[0] : args[0].url;
    if (!url.endsWith('/api/v1/info') || window.__showKem) return r;
    const info = await r.clone().json();
    delete info.kem_suites;
    return new Response(JSON.stringify(info), {status: r.status, headers: r.headers});
  };
})();
"""


# A server that won't hand over someone's synced settings: what it sends
# for them isn't theirs.
BREAK_PREFS = """
(() => {
  const f = window.fetch;
  window.fetch = async (...args) => {
    const req = args[0];
    const url = typeof req === 'string' ? req : req.url;
    const method = typeof req === 'string' ? ((args[1] || {}).method || 'GET') : req.method;
    if (!url.endsWith('/api/v1/me/prefs') || method !== 'GET') return f(...args);
    return new Response(JSON.stringify({ciphertext: btoa('not the settings of this account'), version: 1}),
      {status: 200, headers: {'Content-Type': 'application/json'}});
  };
})();
"""


def recover_with(b, rk):
    b.click_el(b.find_text(".auth-card button", "Use my recovery key", 15))
    b.type(".auth-card textarea", rk.lower().replace("-", " "))
    b.click_el(b.find_text(".auth-card button", "Unlock with recovery key"))


def box_versions(boxes):
    return sorted({base64.b64decode(e["envelope"])[0] for e in boxes})


def test_post_quantum_upgrade(env):
    """An account and device made before post-quantum keys upgrade
    themselves when the app opens (two tabs at once), and everything still
    opens; a device approved after is born with its KEM key, and one
    recovered too, whatever the server hid when it asked for approval. A
    page open while its server starts taking them upgrades once it
    reconnects."""
    name = uniq("quinn")
    a, b2, b3, d = Browser(), Browser(), Browser(), Browser()
    try:
        # Open while the server is updated: the connection drops and comes
        # back, and the page upgrades without a reload.
        cdp(d, "Page.addScriptToEvaluateOnNewDocument", {"source": HIDE_KEM_SUITES})
        cdp(d, "Page.addScriptToEvaluateOnNewDocument", {"source": TRACK_SOCKETS})
        signup(d, uniq("rhea"))
        duid = api_get(d, "/me")["user"]["id"]
        d.wait("return window.__sockets.some(s => s.readyState === 1)", 15, "the live connection")
        check(api_get(d, f"/users/{duid}/pq-keys") is None, "not upgraded while the server doesn't take them")
        dvault = api_get(d, "/vaults")[0]["id"]
        check(box_versions(api_get(d, f"/vaults/{dvault}/keys")["envelopes"]) == [1], "its vault's key, open, sealed with X25519")
        d.js("window.__showKem = true; window.__sockets.forEach(s => s.close())")
        upgraded = lambda: (api_get(d, f"/users/{duid}/pq-keys") and api_get(d, "/devices")[0].get("kem_public")
                            and box_versions(api_get(d, f"/vaults/{dvault}/keys")["envelopes"]) == [2])
        deadline = time.time() + 20
        while time.time() < deadline and not upgraded():
            time.sleep(0.5)
        check(upgraded(), "upgraded once the connection came back, the open vault's key too, without a reload")

        hide = cdp(a, "Page.addScriptToEvaluateOnNewDocument", {"source": HIDE_KEM_SUITES})["identifier"]
        signup(a, name)
        uid = api_get(a, "/me")["user"]["id"]
        check(api_get(a, f"/users/{uid}/pq-keys") is None, "an account made without post-quantum keys")
        check(api_get(a, "/devices")[0].get("kem_public") is None, "and a device without a KEM key")
        vault = api_get(a, "/vaults")[0]["id"]
        check(box_versions(api_get(a, f"/vaults/{vault}/keys")["envelopes"]) == [1], "its vault's key sealed with X25519")

        # The app learns the server takes them: two tabs open at once.
        cdp(a, "Page.removeScriptToEvaluateOnNewDocument", {"identifier": hide})
        first = a.tab()
        a.go(env.url)
        a.new_tab()
        a.go(env.url)
        a.wait("return !!document.querySelector('.card, .ed')", 20, "the second tab opens")
        a.switch(first)
        deadline = time.time() + 20
        while time.time() < deadline:
            devs = api_get(a, "/devices")
            if devs and devs[0].get("kem_public") and api_get(a, f"/users/{uid}/pq-keys"):
                break
            time.sleep(0.5)
        devs = api_get(a, "/devices")
        check(len(devs) == 1 and devs[0].get("kem_public"), "the device has its KEM key (one device, both tabs)")
        keys = api_get(a, f"/users/{uid}/pq-keys")
        check(keys and keys["kem_suite"] == 0x0051, "the account published its post-quantum keys")
        record = a.js(f"return JSON.parse(localStorage.getItem('notekpr.device.{uid}'))")
        check(record.get("kem_seed"), "the KEM key's seed is kept in this browser")
        deadline = time.time() + 20
        while time.time() < deadline and box_versions(api_get(a, f"/vaults/{vault}/keys")["envelopes"]) != [2]:
            time.sleep(0.5)
        check(box_versions(api_get(a, f"/vaults/{vault}/keys")["envelopes"]) == [2], "its own vault key sealed again to its KEM key")
        env_box = api_get(a, f"/devices/{devs[0]['id']}/envelope")["account_envelope"]
        check(base64.b64decode(env_box)[0] == 2, "the account secret sealed to the device's KEM key")

        # Everything still opens after a reload (back where it was, or from
        # the vault's card).
        a.go(env.url)
        a.wait("return !!document.querySelector('.ed .ln') || [...document.querySelectorAll('.card')].some(c => c.textContent.includes('My notes'))", 20, "the app opens")
        if not a.js("return !!document.querySelector('.ed .ln')"):
            a.click_el(a.find_text(".card", "My notes", 20))
            a.click_el(a.find_text(".note-card", "Welcome", 15))
        a.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('Work together')", 15, "the note opens")
        check(True, "the upgraded device opens its notes")

        # A second device, approved now: born with its KEM key, its code
        # covering it.
        b2.go(env.url)
        b2.find(".dev-box input", 20)
        b2.type(".dev-box input", name)
        b2.click(".dev-box button[type=submit]")
        b2.click_el(b2.find_text(".auth-card button", "Approve from another device", 15))
        b2.find(".verify-code", 10)
        code_new = b2.text(".verify-code")
        a.click_el(a.find(".device-banner .btn", 15))
        a.wait(f"return (document.querySelector('.modal .verify-code')||{{}}).textContent == '{code_new}'", 10, "matching code")
        a.click_el(a.find_text(".modal button", "approve"))
        b2.find_text(".card", "My notes", 20)
        new = [d for d in api_get(a, "/devices") if d["id"] != devs[0]["id"]]
        check(len(new) == 1 and new[0].get("kem_public"), "the new device has a KEM key")

        # Recovery in a browser that asked for approval while the server
        # hid that it takes KEM keys: settings the server won't hand over
        # stop it, and the device it recovers isn't that pending one but a
        # new one with a KEM key.
        a.go(env.url + "settings/security")
        a.click_el(a.find_text(".settings-body button", "Create a new recovery key", 15))
        a.answer()
        a.find(".recovery-key", 10)
        rk = a.text(".recovery-key")
        hide3 = cdp(b3, "Page.addScriptToEvaluateOnNewDocument", {"source": HIDE_KEM_SUITES})["identifier"]
        b3.go(env.url)
        b3.find(".dev-box input", 20)
        b3.type(".dev-box input", name)
        b3.click(".dev-box button[type=submit]")
        b3.click_el(b3.find_text(".auth-card button", "Approve from another device", 15))
        b3.find(".verify-code", 10)
        pending = b3.js(f"return JSON.parse(localStorage.getItem('notekpr.device.{uid}')).device_id")
        listed = [d for d in api_get(a, "/devices") if d["id"] == pending]
        check(listed and not listed[0].get("kem_public"), "a pending device registered without a KEM key")
        cdp(b3, "Page.removeScriptToEvaluateOnNewDocument", {"identifier": hide3})
        broken = cdp(b3, "Page.addScriptToEvaluateOnNewDocument", {"source": BREAK_PREFS})["identifier"]
        b3.go(env.url)
        b3.find(".verify-code", 20)
        recover_with(b3, rk)
        b3.find_text(".alert.error", "synced settings", 20)
        active = lambda: sorted(d["id"] for d in api_get(a, "/devices") if d["status"] == "active")
        check(active() == sorted([devs[0]["id"], new[0]["id"]]),
              "settings the server won't hand over stop recovery: no device approved")
        cdp(b3, "Page.removeScriptToEvaluateOnNewDocument", {"identifier": broken})
        b3.go(env.url)
        b3.find(".verify-code", 20)
        recover_with(b3, rk)
        b3.find_text(".card", "My notes", 20)
        recovered = b3.js(f"return JSON.parse(localStorage.getItem('notekpr.device.{uid}'))")
        check(recovered["device_id"] != pending and recovered.get("kem_seed"), "recovery made a device with a KEM key")
        listed = [d for d in api_get(a, "/devices") if d["id"] == recovered["device_id"]]
        check(listed and listed[0].get("kem_public"), "the server lists its KEM key")
        env_box = api_get(b3, f"/devices/{recovered['device_id']}/envelope")["account_envelope"]
        check(base64.b64decode(env_box)[0] == 2, "its account secret sealed to its KEM key")
        # Once the account's post-quantum keys were published, each signed
        # with both halves, as the server noted (#79): the device's own
        # upgrade, the approval, the new recovery key and the recovered
        # device's own approval. The account was set up before, without.
        noted = sorted((e["action"], e["details"].get("hybrid") is True) for e in api_get(a, "/me/audit")
                       if e["action"] in ("account.keys_created", "account.recovery_rotated",
                                          "device.activate", "device.upgrade"))
        check(noted == sorted([("account.keys_created", False), ("device.upgrade", True),
                               ("device.activate", True), ("account.recovery_rotated", True),
                               ("device.activate", True)]), f"each with both halves: {noted}")
        check(not severe_logs(a, b2), "no browser errors")
    finally:
        a.close()
        b2.close()
        b3.close()
        d.close()


# A server from before hybrid signatures (#79): `/info` without them, until
# window.__showHybrid is set.
HIDE_HYBRID = """
(() => {
  const f = window.fetch;
  window.fetch = async (...args) => {
    const r = await f(...args);
    const url = typeof args[0] === 'string' ? args[0] : args[0].url;
    if (!url.endsWith('/api/v1/info') || window.__showHybrid) return r;
    const info = await r.clone().json();
    delete info.hybrid_signatures;
    return new Response(JSON.stringify(info), {status: r.status, headers: r.headers});
  };
})();
"""


def test_post_quantum_signatures(env):
    """Who gets a key, with post-quantum signatures (#79): an account whose
    app first knows a server without them makes a vault and shares it as
    before; once its app sees the server take them, opening the vault
    writes down its own keys, then its member's, and everything it signs
    from then on has both halves. Its member's app takes the log; someone
    who joins then comes with their keys; a new vault starts with them. And
    a server that stops saying it takes them is refused, not believed."""
    a, b, c = Browser(), Browser(), Browser()
    try:
        an, bn, cn = uniq("ines"), uniq("jude"), uniq("kofi")
        hide = cdp(a, "Page.addScriptToEvaluateOnNewDocument", {"source": HIDE_HYBRID})["identifier"]
        signup(a, an)
        signup(b, bn)
        signup(c, cn)
        a.click(".vault-btn")
        a.click_el(a.find_text(".vault-menu button", "New vault"))
        a.type(".modal input", "Choir")
        a.click(".modal button[type=submit]")
        a.find_text(".page-head h1", "Choir", 15)
        vault = [v["id"] for v in api_get(a, "/vaults")]
        a.click(".sb-bottom button:nth-child(2)")
        invite(a, bn, by=b)
        a.chord(KEYS["escape"])
        log = lambda: api_get(a, f"/vaults/{vid}/log")["entries"]
        vid = next(v for v in vault if any(e["body"]["kind"] == "add" for e in api_get(a, f"/vaults/{v}/log")["entries"]))
        check(all("pq_signature" not in e for e in log()), "made and shared as before: Ed25519 alone")
        check(all("pq" not in e["body"].get("member", e["body"].get("owner", {})) for e in log()), "nobody's post-quantum keys in it yet")

        # The app sees the server take them: opening the vault writes down
        # the owner's keys, then the member's.
        cdp(a, "Page.removeScriptToEvaluateOnNewDocument", {"identifier": hide})
        a.go(env.url)
        a.find(".ed .ln, .page-head", 20)
        kinds = lambda: [(e["body"]["kind"], e["body"].get("member", {}).get("user_id")) for e in log()]
        aid, bid = api_get(a, "/me")["user"]["id"], api_get(b, "/me")["user"]["id"]
        deadline = time.time() + 30
        while time.time() < deadline and ("pq_keys", bid) not in kinds():
            time.sleep(0.5)
        written = [k for k in kinds() if k[0] == "pq_keys"]
        check(written[:2] == [("pq_keys", aid), ("pq_keys", bid)], f"its own keys first, then its member's: {written}")
        entries = log()
        first = next(i for i, e in enumerate(entries) if e["body"]["kind"] == "pq_keys")
        check(all("pq_signature" in e for e in entries[first:]), "from its own keys on, both halves")
        # Its member's app takes the log (and the vault opens).
        b.go(env.url)
        b.click(".vault-btn")
        b.click_el(b.find_text(".vault-menu button", "Choir", 15))
        b.find_text(".page-head h1", "Choir", 15)
        check(not b.js("return !!document.querySelector('.alert.error')"), "the member's app takes the log")

        # Someone who joins comes with their keys.
        a.click(".vault-btn")
        a.click_el(a.find_text(".vault-menu button", "Choir", 15))
        a.find_text(".page-head h1", "Choir", 15)
        a.click(".sb-bottom button:nth-child(2)")
        invite(a, cn, by=c)
        a.chord(KEYS["escape"])
        cid = api_get(c, "/me")["user"]["id"]
        added = [e for e in log() if e["body"]["kind"] == "add" and e["body"]["member"]["user_id"] == cid]
        check(added and added[0]["body"]["member"].get("pq") and "pq_signature" in added[0],
              "a new member joins with their keys, signed with both halves")

        # A new vault starts with them.
        a.click(".vault-btn")
        a.click_el(a.find_text(".vault-menu button", "New vault"))
        a.type(".modal input", "Band")
        a.click(".modal button[type=submit]")
        a.find_text(".page-head h1", "Band", 15)
        made = [api_get(a, f"/vaults/{v['id']}/log")["entries"] for v in api_get(a, "/vaults") if v["id"] not in vault]
        check(len(made) == 1 and made[0][0]["body"]["owner"].get("pq") and all("pq_signature" in e for e in made[0]),
              "a new vault's log starts with its creator's keys, both halves throughout")

        # A server that stops saying it takes them: refused, not believed.
        cdp(a, "Page.addScriptToEvaluateOnNewDocument", {"source": HIDE_HYBRID})
        a.go(env.url)
        a.find(".ed .ln, .page-head", 20)
        a.click(".vault-btn")
        a.click_el(a.find_text(".vault-menu button", "New vault"))
        a.type(".modal input", "Duo")
        a.click(".modal button[type=submit]")
        a.find_text(".toast", "post-quantum signatures", 15)
        check(True, "a server that stops listing them is refused")
        check(not severe_logs(b, c), "no browser errors")
    finally:
        a.close()
        b.close()
        c.close()
