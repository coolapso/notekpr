"""Browser tests: offline use and coming back — the local copy, tabs and
starting offline, catching up, a session ended or an app outdated while
away, a note deleted while someone wrote in it offline. suite.py runs them
(TESTS)."""
import time

import wd
from common import (
    uniq, check, severe_logs, new_note, share, api_delete, cdp, TRACK_SOCKETS, api_get, local_copy,
)
from wd import Browser, KEYS, signup


# Like TRACK_SOCKETS, and new WebSockets fail while window.__wsBlocked is set
# (as while a server restarts), without cutting the page's other requests.
BLOCKABLE_SOCKETS = """
(() => {
  const W = window.WebSocket;
  window.__sockets = [];
  window.__wsBlocked = false;
  window.WebSocket = class extends W {
    constructor(...a) {
      if (window.__wsBlocked) throw new DOMException('blocked by the test', 'NetworkError');
      super(...a);
      window.__sockets.push(this);
    }
  };
})();
"""


# Holds the server's `synced` messages (a vault's catch-up is over) from the
# start; everything else arrives. window.__holdOnly(id) hands over those of
# other vaults than `id` (and lets theirs through from then on),
# window.__release() all of them.
HOLD_SYNCED = """
(() => {
  const W = window.WebSocket;
  window.__holding = true;
  window.__held = [];
  const holds = m => m.type === 'synced' && (window.__holding === true || window.__holding === m.vault_id);
  window.WebSocket = class extends W {
    set onmessage(f) {
      super.onmessage = f && (e => {
        if (window.__holding && typeof e.data === 'string' && holds(JSON.parse(e.data))) {
          window.__held.push([f, e]);
          return;
        }
        f(e);
      });
    }
    get onmessage() { return super.onmessage; }
  };
  const hand_over = () => {
    const held = window.__held;
    window.__held = [];
    held.forEach(([f, e]) => holds(JSON.parse(e.data)) ? window.__held.push([f, e]) : f(e));
  };
  window.__holdOnly = id => { window.__holding = id; hand_over(); };
  window.__release = () => { window.__holding = false; hand_over(); };
})();
"""


def set_offline(b, offline):
    """Cut this browser off the network (ChromeDriver's network conditions), or reconnect it."""
    if offline:
        wd.req("POST", b.p("/chromium/network_conditions"),
               {"network_conditions": {"offline": True, "latency": 0, "download_throughput": 0, "upload_throughput": 0}})
    else:
        wd.req("DELETE", b.p("/chromium/network_conditions"))


def test_local_copy(env):
    a, b = Browser(), Browser()
    try:
        an, bn = uniq("cora"), uniq("dan")
        signup(a, an)
        signup(b, bn)
        a.click(".vault-btn")
        a.click_el(a.find_text(".vault-menu button", "New vault"))
        a.type(".modal input", "Trip")
        a.click(".modal button[type=submit]")
        a.find_text(".page-head h1", "Trip", 15)
        a.click_el(a.find_text(".qa", "New note"))
        a.find(".note-title", 10)
        time.sleep(0.5)
        a.keys("Packing" + KEYS["enter"])
        time.sleep(0.5)
        a.keys("tent and stove")
        time.sleep(0.8)
        url = a.js("return location.pathname")
        vault = url.split("/")[2]
        share(a, ".sb-bottom button:nth-child(2)", bn, by=b)
        b.go(env.url.rstrip("/") + url)
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('tent and stove')", 20, "dan sees the note")
        time.sleep(3)
        copy = local_copy(b)
        check(any(vault in k for k in copy["keys"]), "the browser keeps a local copy of the vault")
        check("tent and stove" not in copy["text"] and "Packing" not in copy["text"], "the local copy is encrypted")
        b.js("window.__locks = null; navigator.locks.query().then(q => window.__locks = q.held.map(l => l.name))")
        b.wait("return window.__locks !== null", 10, "querying locks")
        check(sum(n.startswith("notekpr-cache-") for n in b.js("return window.__locks")) == 1, "one tab holds the right to write the copy")
        # Away while the note changes, then back: the copy is shown and catches up.
        b.go("about:blank")
        start = "const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();"
        a.js(start)
        a.keys(" and a map")
        time.sleep(1)
        b.logs()
        b.go(env.url.rstrip("/") + url)
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('and a map')", 20, "dan gets the edit made while away")
        restored = [l.get("message", "") for l in b.logs() or [] if "from this browser's copy" in l.get("message", "")]
        check(any(vault in m and "catching up from 0" not in m for m in restored), "the vault opens from the local copy and catches up from where it was")
        check(True, "changes made while away arrive")
        b.js(start)
        b.keys(" and boots")
        a.wait("return document.querySelector('.ed').textContent.includes('and boots')", 10, "cora gets dan's edit")
        check(True, "editing after opening from the local copy syncs")
        # Losing access deletes the copy.
        a.click(".sb-bottom button:nth-child(2)")
        a.find_text(".people .person", bn.capitalize(), 10)
        a.click(".people .person .icon-btn[title^='Remove access']")
        a.answer()
        b.wait("return !location.pathname.includes('%s')" % vault, 15, "dan is sent away from the vault")
        time.sleep(1)
        check(not any(vault in k for k in local_copy(b)["keys"]), "losing access deletes the local copy")
        check(not severe_logs(a, b), "no browser errors")
    finally:
        a.close()
        b.close()


def test_offline_tabs(env):
    b = Browser()
    try:
        signup(b, uniq("ola"))
        new_note(b, "Draft", "start")
        url = b.js("return location.href")
        tab_a = b.tab()
        tab_b = b.new_tab()
        b.go(url)
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('start')", 20, "tab B opens the note")
        end = "const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();"
        env.stop_server()
        time.sleep(1)
        # Both tabs edit while offline; then the first one is closed.
        b.switch(tab_a)
        b.js(end)
        b.keys(" fromA")
        time.sleep(1)
        b.switch(tab_b)
        b.js(end)
        b.keys(" fromB")
        time.sleep(1)
        b.switch(tab_a)
        b.close_tab()
        b.switch(tab_b)
        env.start_server()
        b.go(url)
        b.find_text(".toast", "Sending changes saved while offline", 30)
        check(True, "taking over changes saved while offline says so")
        b.wait("const t = document.querySelector('.ed') && document.querySelector('.ed').textContent; return t && t.includes('fromA') && t.includes('fromB')", 30,
               "both offline edits after reconnecting")
        check(True, "unsent changes of a closed tab survive another tab's")
        # Acknowledged by the server: nothing unsent is left, the closed tab's
        # stored changes included.
        b.wait("return Object.keys(localStorage).filter(k => k.startsWith('notekpr.pending.')).length === 0", 30, "everything sent")
        check(True, "the taken-over changes are sent and their storage is cleared")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_offline_start(env):
    b = Browser()
    try:
        signup(b, uniq("otto"))
        new_note(b, "Trip", "pack the tent")
        note_url = b.js("return location.href")
        time.sleep(3)  # the local copy is written
        b.go(env.url + "settings/devices")
        b.find(".offline-toggle", 15)
        b.click(".offline-toggle")
        b.answer(yes=False)
        b.wait("return !document.querySelector('.offline-toggle').checked && !document.querySelector('.offline-toggle').disabled", 5, "the toggle back off")
        check(not any(k.startswith("notekpr.offline.") for k in b.js("return Object.keys(localStorage)")), "cancelling leaves offline use off")
        b.click(".offline-toggle")
        b.answer()
        b.wait("return !!navigator.serviceWorker.controller && Object.keys(localStorage).some(k => k.startsWith('notekpr.offline.data.'))", 20,
               "the offline setting to take effect")
        check(True, "offline use can be turned on")
        # A page of its own doesn't take the app's place in its copy.
        b.go(env.url + "licenses.html")
        b.wait("return document.querySelector('h1')?.textContent === 'Licences'", 10, "the licences page")
        env.stop_server()
        b.go(note_url)
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('pack the tent')", 30,
               "the note without the server")
        check(True, "the app starts and shows notes without the server")
        end = "const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();"
        b.js(end)
        b.keys(" and a stove")
        time.sleep(1)
        check(b.js("return Object.keys(localStorage).some(k => k.startsWith('notekpr.pending.'))"), "offline edits are kept")
        env.start_server()
        b.wait("return Object.keys(localStorage).filter(k => k.startsWith('notekpr.pending.')).length === 0", 60, "the edit to sync")
        check(True, "edits made after an offline start sync when the server is back")
        b.go(note_url)
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('and a stove')", 20, "the synced note")
        b.go(env.url + "settings/devices")
        b.find(".offline-toggle", 15)
        check(b.js("return document.querySelector('.offline-toggle').checked"), "the setting shows as on")
        b.click(".offline-toggle")
        b.js("window.__regs = null; navigator.serviceWorker.getRegistrations().then(r => window.__regs = r.length)")
        b.wait("return !Object.keys(localStorage).some(k => k.startsWith('notekpr.offline.')) && window.__regs !== null", 20, "the offline data to go")
        b.wait("navigator.serviceWorker.getRegistrations().then(r => window.__regs = r.length); return window.__regs === 0", 20, "the app copy to go")
        check(True, "turning it off removes the stored keys and the app copy")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_copies_wait_for_catch_up(env):
    b = Browser()
    row = "Array.from(document.querySelectorAll('.tree-row')).find(r => r.querySelector('.name')?.textContent === arguments[0])"
    def menu(item):
        b.context_click(b.js("return " + row + ".querySelector('.tree-item')", "Trip"))
        b.click_el(b.find_text(".tree-menu button", item, 5))
    def toast(text):
        b.wait("return Array.from(document.querySelectorAll('.toast')).some(t => t.textContent.includes(arguments[0]))", 10, "the toast", text)
    try:
        signup(b, uniq("cato"))
        new_note(b, "Trip", "Pack the tent")
        b.click(".vault-btn")
        b.click_el(b.find_text(".vault-menu button", "New vault"))
        b.type(".modal input", "Archive")
        b.click(".modal button[type=submit]")
        b.find_text(".page-head h1", "Archive", 15)
        b.click(".vault-btn")
        b.click_el(b.find_text(".vault-menu button", "My notes", 10))
        b.find_text(".page-head h1", "My notes", 15)
        b.wait("return !!" + row, 10, "Trip in the tree", "Trip")
        # Opened again: the server hasn't said yet that it sent everything.
        cdp(b, "Page.addScriptToEvaluateOnNewDocument", {"source": HOLD_SYNCED})
        b.go(b.js("return location.href"))
        here = b.js("return location.pathname.split('/')[2]")
        b.wait("return !!" + row + " && window.__held?.some(([f, e]) => JSON.parse(e.data).vault_id === arguments[1])", 20,
               "Trip in the tree, its vault catching up", "Trip", here)
        # The other vaults have caught up.
        b.js("window.__holdOnly(arguments[0])", here)
        menu("Duplicate")
        toast("hasn't all arrived")
        check(not b.js("return !!" + row, "Trip 2"), "no copy is made while its vault is catching up")
        for _ in range(20):
            menu("Move to vault")
            b.find(".modal .mtv-name", 5)
            if b.js("return Array.from(document.querySelectorAll('.mtv-vault option')).map(o => o.textContent)") == ["Archive"]:
                break
            b.chord(KEYS["escape"])
            b.wait("return !document.querySelector('.modal')", 5, "the dialog closes")
            time.sleep(0.5)
        b.wait("return !document.querySelector('.modal button[type=submit]').disabled", 5, "Archive offered")
        b.click(".modal button[type=submit]")
        toast("hasn't arrived")
        check(b.js("return !!document.querySelector('.modal') && !!" + row, "Trip"), "nor moved to another vault")
        b.chord(KEYS["escape"])
        b.wait("return !document.querySelector('.modal')", 5, "the dialog closes")
        # Caught up, it can.
        b.js("window.__release()")
        menu("Duplicate")
        b.wait("return !!" + row, 10, "the copy", "Trip 2")
        check(True, "once it has caught up, it can")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_session_ended_while_away(env):
    b = Browser()
    try:
        cdp(b, "Page.addScriptToEvaluateOnNewDocument", {"source": BLOCKABLE_SOCKETS})
        signup(b, uniq("sam"))
        # A quiet page: settings saved (1.5 s after a change), nothing else
        # due — a request answered 401 would sign it out by another way.
        time.sleep(3)
        # Away (no WebSocket) while the session ends — say, a demo server
        # that started over: no event can tell the page.
        b.js("window.__wsBlocked = true; window.__sockets.forEach(s => s.close())")
        sessions = api_get(b, "/me/sessions") or []
        check(len(sessions) == 1 and api_delete(b, f"/me/sessions/{sessions[0]['id']}") == 204,
              "the session ends while the page has no connection")
        b.js("window.__wsBlocked = false")
        b.wait("return !!document.querySelector('.dev-box')", 30, "the sign-in page")
        check("Your session ended" in b.js("return document.body.innerText"),
              "back, the server refuses the socket's session and the page signs out (not \"offline\" for ever)")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_outdated(env):
    """The server needs a newer app: the page says so, stops syncing, keeps
    edits in the browser and sends them once reloaded."""
    b = Browser()
    pending = "return Object.keys(localStorage).filter(k => k.startsWith('notekpr.pending.') && localStorage.getItem(k) !== '[]').length"
    try:
        cdp(b, "Page.addScriptToEvaluateOnNewDocument", {"source": BLOCKABLE_SOCKETS})
        signup(b, uniq("otto"))
        new_note(b, "Kept", "first")
        b.wait(pending + " === 0", 20, "the note is synced")
        # As a server answers a page too old for it (development builds are
        # never refused, so the test hands the page that answer itself).
        b.js("""const m = JSON.stringify({type: 'error', code: 'update_required', vault_id: null,
                  message: 'this server needs notekpr 9.0.0 or newer: update this app'});
                window.__sockets.forEach(s => s.dispatchEvent(new MessageEvent('message', {data: m})));""")
        b.find(".outdated-banner", 10)
        check("out of date" in b.text(".outdated-banner"), "the page says it is out of date and to reload")
        b.js("const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();")
        b.keys(" second")
        time.sleep(1.5)
        check(b.js(pending) > 0 and "Out of date" in b.text(".sync"), "edits made meanwhile wait in the browser, not sent")
        b.shot("outdated-banner")
        b.click(".outdated-banner button")
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('first second')", 30, "the reloaded page has the edit")
        b.wait(pending + " === 0", 30, "the kept edit is sent")
        check(not b.js("return !!document.querySelector('.outdated-banner')"), "reloaded: the banner is gone")
        check(True, "reloaded, the kept edits are sent")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_recovered_copy(env):
    a, b = Browser(), Browser()
    try:
        an, bn = uniq("rho"), uniq("rex")
        signup(a, an)
        signup(b, bn)
        a.click(".vault-btn")
        a.click_el(a.find_text(".vault-menu button", "New vault"))
        a.type(".modal input", "Kitchen")
        a.click(".modal button[type=submit]")
        a.find_text(".page-head h1", "Kitchen", 15)
        new_note(a, "Soup", "leeks and potatoes")
        path = a.js("return location.pathname")
        vid, oid = path.split("/")[2], path.split("/")[3]
        share(a, ".sb-bottom button:nth-child(2)", bn, by=b)
        cdp(b, "Page.addScriptToEvaluateOnNewDocument", {"source": TRACK_SOCKETS})
        b.go(env.url.rstrip("/") + path)
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('potatoes')", 20, "rex sees the note")
        # Rex loses his connection and keeps writing; meanwhile the owner
        # deletes the note for good.
        set_offline(b, True)
        b.js("window.__sockets.forEach(s => s.close())")
        b.wait("return (document.querySelector('.sync .lbl')||{}).textContent.startsWith('Offline')", 20, "rex offline")
        b.js("const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();")
        b.keys(" and a pinch of salt")
        time.sleep(1)
        check(api_delete(a, f"/vaults/{vid}/objects/{oid}") == 204, "the owner deletes the note permanently")
        set_offline(b, False)
        b.wait("return Array.from(document.querySelectorAll('.tree-row')).some(r => r.textContent.includes('Soup (recovered)'))", 40,
               "the recovered copy")
        check(True, "unsent edits of a note deleted meanwhile are kept as a \"(recovered)\" copy")
        b.js("Array.from(document.querySelectorAll('.tree-row')).find(r => r.textContent.includes('Soup (recovered)')).querySelector('.tree-item').click()")
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('pinch of salt')", 20, "its text")
        check(True, "the copy holds what was written offline")
        check(not severe_logs(a, b), "no browser errors")
    finally:
        a.close()
        b.close()
