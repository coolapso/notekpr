"""Browser tests: administration, limits and signing in — the admin
pages, a vault's storage, limits per person, device codes, an app's sign-in.
suite.py runs them (TESTS)."""
import base64, json, socket, time

from common import (
    ADMIN, ADMIN2, ADMIN3, uniq, check, severe_logs, new_note, api_patch, cdp, api_get, server_db,
)
from wd import Browser, KEYS, signup


def test_admin(env):
    """Instance limits and read-only mode from the Administration settings."""
    a, b = Browser(), Browser()
    pending = "return Object.keys(localStorage).filter(k => k.startsWith('notekpr.pending.') && localStorage.getItem(k) !== '[]').length"
    choose = "const s = document.querySelector(arguments[0]); s.value = arguments[1]; s.dispatchEvent(new Event('change', {bubbles: true}));"
    number = "const i = document.querySelector(arguments[0]); i.value = arguments[1]; i.dispatchEvent(new Event('input', {bubbles: true}));"
    try:
        signup(a, ADMIN)
        rob = uniq("rob")
        signup(b, rob)  # owns the vault made at sign-up
        a.go(env.url + "settings/admin")
        a.find(".instance-settings .save-limits", 15)
        check(a.js("return document.querySelector('.instance-status').textContent.startsWith('Accepting changes')"), "the instance settings say the server accepts changes")
        version = api_get(a, "/info")["version"]
        a.find(".server-version", 10)
        check(a.text(".server-version") == f"Server version {version}", "the admin page shows the server's version")
        a.js(choose, ".vaults-per-user .limit-kind", "max")
        a.find(".vaults-per-user .limit-num", 5)
        a.js(number, ".vaults-per-user .limit-num", "1")
        a.click(".save-limits")
        a.find_text(".toast", "Instance settings saved", 10)
        check(True, "administrators set a limit of vaults per person")
        b.click(".vault-btn")
        b.click_el(b.find_text(".vault-menu button", "New vault"))
        b.type(".modal input", "Second")
        b.click(".modal button[type=submit]")
        b.find_text(".toast", "you can own 1 vault on this server", 10)
        check(True, "a second vault is refused, saying why")
        b.chord(KEYS["escape"])
        # Rob's own allowance.
        row = f"[data-user='{rob.capitalize()}']"
        a.find(row, 10)
        check("owns 1 of 1 vault" in a.text(f"{row} .allowance-usage"), "the accounts list shows what someone owns of what they may")
        a.click(f"{row} .limits-btn")
        a.js(choose, f"{row} .vault-allowance .limit-kind", "max")
        a.find(f"{row} .vault-allowance .limit-num", 5)
        a.js(number, f"{row} .vault-allowance .limit-num", "2")
        a.click(f"{row} .save-allowances")
        a.wait(f"return (document.querySelector(\"{row} .allowance-usage\")?.textContent || '').includes('1 of 2 vaults')", 10, "rob may own 2 vaults")
        a.shot("admin-limits")
        b.click(".vault-btn")
        b.click_el(b.find_text(".vault-menu button", "New vault"))
        b.type(".modal input", "Second")
        b.click(".modal button[type=submit]")
        b.find_text(".page-head h1", "Second", 15)
        check(True, "a person's own allowance lets them create more")

        # The oldest app version: older apps are told to update (this page,
        # a development build, never is).
        a.type(".oldest-app-version", "0.6.0")
        a.click(".save-oldest-app")
        deadline = time.time() + 10
        while api_get(a, "/admin/settings")["settings"].get("oldest_app_version") != "0.6.0":
            if time.time() > deadline:
                raise AssertionError("the oldest app version wasn't saved")
            time.sleep(0.2)
        check(True, "administrators raise the oldest app version the server accepts")

        # The server's settings, in force at once (no restart).
        def server_settings(size, directory):
            a.js(number, ".max-attachment-mb .limit-num", str(size))
            a.js(choose, ".user-directory select", directory)
            # (Clear of the toast at the bottom.)
            a.js("document.querySelector('.save-server-settings').scrollIntoView({block: 'center'})")
            a.click(".save-server-settings")
            deadline = time.time() + 10
            while (lambda s: (s["max_attachment_mb"], s["user_directory"]))(
                    api_get(a, "/admin/settings")["settings"]) != (size, directory):
                if time.time() > deadline:
                    raise AssertionError("the server settings weren't saved")
                time.sleep(0.2)

        server_settings(1, "search")
        check(api_get(a, "/info")["max_attachment_bytes"] == 1 << 20,
              "administrators change the server's sizes and whom sharing suggests, and apps learn them at once")
        a.js("document.querySelector('.server-settings').scrollIntoView({block: 'center'})")
        a.shot("admin-server")
        server_settings(25, "private")

        # A page elsewhere where people manage their account (the sign-in
        # provider's, a hosted service's): linked from the menu under one's
        # name and from Settings → Account, saying where it goes.
        def account_page(url, label):
            a.js("const i = document.querySelector('.account-page-url'); i.value = arguments[0]; i.dispatchEvent(new Event('input', {bubbles: true}));", url)
            a.js("const i = document.querySelector('.account-page-label'); i.value = arguments[0]; i.dispatchEvent(new Event('input', {bubbles: true}));", label)
            a.js("document.querySelector('.save-account-page').scrollIntoView({block: 'center'})")
            a.click(".save-account-page")
            deadline = time.time() + 10
            while (api_get(a, "/info") or {}).get("account_page", {}).get("url") != url:
                if time.time() > deadline:
                    raise AssertionError("the account page wasn't saved")
                time.sleep(0.2)
            b.js("location.reload()")
            b.find(".sb-user .user-btn", 20)
            b.click(".sb-user .user-btn")
            b.find(".menu .account-page", 10)
            return b.text(".menu .account-page"), b.js("return document.querySelector('.menu .account-page').getAttribute('href')")

        text, href = account_page("https://auth.example.org/", "")
        check(text.startswith("Account at auth.example.org") and href == "https://auth.example.org/",
              "administrators link an account page elsewhere: in everyone's menu, saying where it goes")
        # Feedback, below it: to notekpr's makers unless the server's
        # operator says otherwise (NOTEKPR_FEEDBACK_URL).
        check(b.js("""const m = [...document.querySelectorAll('.sb-user .menu > *')];
                      const at = c => m.findIndex(e => e.classList.contains(c));
                      return at('feedback-page') === at('account-page') + 1;""")
              and b.text(".menu .feedback-page").startswith("Feedback")
              and b.js("return document.querySelector('.menu .feedback-page').getAttribute('href')")
              == "https://account.notekpr.md/account/feedback",
              "the menu under one's name has a Feedback link, below the account page's")
        b.shot("account-page-menu")
        text, _ = account_page("https://auth.example.org/", "Password & 2FA")
        check(text.startswith("Password & 2FA"), "and what the link says")
        b.go(env.url + "settings/account")
        b.find(".account-page-line .account-page", 15)
        check(b.text(".account-page-line .account-page").startswith("Password & 2FA")
              and "auth.example.org" in b.text(".account-page-line .account-page-host"),
              "Settings → Account links it too, saying where it goes")
        b.shot("account-page-settings")
        api_patch(a, "/admin/settings", {"account_page_url": "", "account_page_label": ""})

        # An admin client for a billing system: its own token and scopes.
        token_call = """window.__api = undefined;
            fetch('/api/v1' + arguments[1], {method: arguments[2], body: arguments[3] ? JSON.stringify(arguments[3]) : undefined,
              headers: {'Content-Type': 'application/json', Authorization: 'Bearer ' + arguments[0]}})
              .then(r => { window.__api = r.status; }, () => { window.__api = 0; });"""

        def with_token(token, path, method="GET", body=None):
            a.js(token_call, token, path, method, body)
            a.wait("return window.__api !== undefined", 10, "API answer")
            return a.js("return window.__api")

        a.type(".admin-client-new .client-name", "billing")
        a.js("document.querySelector('.admin-client-new .create-client').click()")
        a.find(".new-admin-token pre", 10)
        token = a.text(".new-admin-token pre").strip()
        check(token.startswith("notekpr_a_"), "a new admin client's token is shown once")
        check(with_token(token, "/admin/users") == 200 and with_token(token, "/admin/settings", "PATCH", {"read_only": True}) == 403,
              "its token reads and does what its scopes allow, nothing else")
        check(with_token(token, "/vaults") == 401, "and opens no vault")
        a.find("[data-client='billing'] .revoke-token", 10)
        a.js("document.querySelector('.new-admin-token').scrollIntoView()")
        a.shot("admin-clients")
        a.js("document.querySelector(\"[data-client='billing'] .revoke-token\").click()")
        a.wait("return !document.querySelector(\"[data-client='billing'] .revoke-token\")", 10, "the token is revoked")
        check(with_token(token, "/admin/users") == 401, "a revoked token stops working at once")

        # Read-only: people keep writing, their edits wait in the browser.
        new_note(b, "While read-only", "first words")
        b.wait(pending + " === 0", 20, "the note is synced")
        a.js("document.querySelector('.read-only-toggle').click()")
        b.find(".read-only-banner", 10)
        check("read-only" in b.text(".read-only-banner"), "everyone is told at once that the server is read-only")
        b.keys(" and more")
        time.sleep(1.5)
        check(b.js(pending) > 0 and "Read-only" in b.text(".sync"), "edits are kept in the browser, not sent")
        b.shot("read-only-banner")
        a.js("document.querySelector('.read-only-toggle').click()")
        b.wait("return !document.querySelector('.read-only-banner')", 10, "the banner goes")
        b.wait(pending + " === 0", 20, "the kept edits are sent")
        check(True, "writable again: kept edits are sent right away")
        b.js("location.reload()")
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('first words and more')", 20, "the edit is on the server")
        # Refused on purpose: the second vault, and the admin client's calls.
        refused = ["/api/v1/vaults - Failed to load resource: the server responded with a status of 403",
                   "/api/v1/vaults - Failed to load resource: the server responded with a status of 401",
                   "/api/v1/admin/settings - Failed to load resource: the server responded with a status of 403",
                   "/api/v1/admin/users - Failed to load resource: the server responded with a status of 401"]
        check(all(any(r in m for r in refused) for m in severe_logs(a, b)), "no browser errors but what was refused on purpose")
    finally:
        # Other tests share this server.
        api_patch(a, "/admin/settings", {"read_only": False, "vaults_per_user": "unlimited", "oldest_app_version": "",
                                         "account_page_url": "", "account_page_label": ""})
        a.close()
        b.close()


def test_vault_storage(env):
    """A vault's id and size in its settings; a full vault keeps its edits
    until an administrator gives it room."""
    a, b = Browser(), Browser()
    pending = "return Object.keys(localStorage).filter(k => k.startsWith('notekpr.pending.') && localStorage.getItem(k) !== '[]').length"
    choose = "const s = document.querySelector(arguments[0]); s.value = arguments[1]; s.dispatchEvent(new Event('change', {bubbles: true}));"
    number = "const i = document.querySelector(arguments[0]); i.value = arguments[1]; i.dispatchEvent(new Event('input', {bubbles: true}));"
    try:
        signup(a, ADMIN2)
        tina = uniq("tina")
        signup(b, tina)  # owns the vault made at sign-up
        new_note(b, "Full of words", "first words")
        b.wait(pending + " === 0", 20, "the note is synced")
        vid = next(v["id"] for v in api_get(b, "/vaults") if v.get("kind", "regular") == "regular")

        # The administrator finds it by its id and gives it no room.
        a.go(env.url + "settings/admin")
        a.find(".vault-search-id", 15)
        a.type(".vault-search-id", vid)
        a.click(".vault-search button[type=submit]")
        row = f"[data-vault='{vid}']"
        a.wait(f"return document.querySelectorAll('.admin-vaults .list-row').length === 1 && !!document.querySelector(\"{row}\")", 10, "the vault is found by its id")
        check(a.text(f"{row} .vault-usage").startswith(tina.capitalize()), "administrators see its owner and size, not its name")
        a.click(f"{row} .vault-limit-btn")
        a.js(choose, f"{row} .storage-allowance .limit-kind", "max")
        a.find(f"{row} .storage-allowance .limit-num", 5)
        a.js(number, f"{row} .storage-allowance .limit-num", "0")
        a.click(f"{row} .save-vault-limit")
        a.find_text(".toast", "Vault limit saved", 10)
        a.wait(f"return !!document.querySelector(\"{row} .pill.warn\")", 10, "the vault shows as full")
        a.shot("admin-vaults")

        # Its members are told at once; their edits wait in the browser.
        b.find(".vault-full-banner", 10)
        check("is full" in b.text(".vault-full-banner"), "its members are told at once that it is full")
        b.keys(" and more")
        time.sleep(1.5)
        check(b.js(pending) > 0 and "Vault full" in b.text(".sync"), "edits are kept in the browser, not sent")
        b.shot("vault-full")
        b.click(".vault-full-banner .btn")
        # (textContent: WebDriver's text is empty while the dialog fades in)
        b.wait("return document.querySelector('.vault-storage .vault-id')?.textContent === arguments[0]", 10, "the vault's id", vid)
        check(True, "vault settings show its id, to give to an administrator")
        b.wait("return (document.querySelector('.storage-use')?.textContent || '').includes('of 0 B')", 10, "the settings show what it takes of its limit")
        check("It is full" in b.js("return document.querySelector('.storage-help').textContent"), "and what makes room")
        b.shot("vault-storage")
        b.chord(KEYS["escape"])

        # Room again: the kept edits go out.
        a.click(f"{row} .vault-limit-btn")
        a.js(choose, f"{row} .storage-allowance .limit-kind", "default")
        a.click(f"{row} .save-vault-limit")
        b.wait("return !document.querySelector('.vault-full-banner')", 10, "the banner goes")
        b.wait(pending + " === 0", 20, "the kept edits are sent")
        check(True, "with room again, kept edits are sent right away")
        b.js("location.reload()")
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('first words and more')", 20, "the edit is on the server")

        # Quick notes have a limit of their own, the person's: not among the
        # vaults, but under their Limits. Their owner hears of them as such,
        # with no vault settings to show, and their page shows the room.
        qid = next(v["id"] for v in api_get(b, "/vaults") if v.get("kind") == "quick_notes")
        a.click(".vault-search .btn.ghost")
        a.type(".vault-search-id", qid)
        a.click(".vault-search button[type=submit]")
        a.find_text(".admin-vaults p", "No vault found", 10)
        check(a.js("return getComputedStyle(document.querySelector('.admin-vaults')).overflowY") == "auto",
              "quick notes aren't among the vaults, and the vault list scrolls inside its box")
        person = f"[data-user='{tina.capitalize()}']"
        a.click(f"{person} .limits-btn")
        a.js(choose, f"{person} .quick-notes-storage-allowance .limit-kind", "max")
        a.find(f"{person} .quick-notes-storage-allowance .limit-num", 5)
        a.js(number, f"{person} .quick-notes-storage-allowance .limit-num", "0")
        a.click(f"{person} .save-allowances")
        a.find_text(f"{person} .pill", "Personal storage full", 10)
        b.find(".vault-full-banner", 10)
        check("Your personal storage is full" in b.text(".vault-full-banner")
              and not b.js("return !!document.querySelector('.vault-full-banner .btn')"),
              "full quick notes are named as such, without vault settings")
        b.click(".sb-quick .sb-link")
        b.find(".qn-storage .meter.full", 10)
        check("full" in b.js("return document.querySelector('.qn-storage').textContent"),
              "the quick notes page shows their room and what makes more")
        a.click(f"{person} .limits-btn")
        a.js(choose, f"{person} .quick-notes-storage-allowance .limit-kind", "default")
        a.click(f"{person} .save-allowances")
        b.wait("return !document.querySelector('.vault-full-banner')", 10, "the banner goes")

        # The server's storage (a family's or a team's room): every vault is
        # full, and that is said once, without a vault's settings to show.
        api_patch(a, "/admin/settings", {"max_storage_mb": 0})
        b.find_text(".vault-full-banner", "The server's storage is full", 10)
        check(not b.js("return !!document.querySelector('.vault-full-banner .btn')"),
              "a full server is said once, not vault by vault")
        a.go(env.url + "settings/admin")
        a.wait("return (document.querySelector('.instance-status')?.textContent || '').startsWith('Full')", 15, "the instance status")
        check(True, "administrators see the server is full")
        api_patch(a, "/admin/settings", {"max_storage_mb": "unlimited"})
        b.wait("return !document.querySelector('.vault-full-banner')", 10, "the banner goes")
        check(not severe_logs(a, b), "no browser errors")
    finally:
        # Other tests share this server.
        api_patch(a, "/admin/settings", {"max_storage_mb": "unlimited"})
        a.close()
        b.close()



def test_person_limits(env):
    """Limits per person: past their daily allowance someone's edits wait in
    the browser, which says until when; a suspension says so too; and
    administrators see who ran into the limits."""
    a, b = Browser(), Browser()
    pending = "return Object.keys(localStorage).filter(k => k.startsWith('notekpr.pending.') && localStorage.getItem(k) !== '[]').length"
    choose = "const s = document.querySelector(arguments[0]); s.value = arguments[1]; s.dispatchEvent(new Event('change', {bubbles: true}));"
    number = "const i = document.querySelector(arguments[0]); i.value = arguments[1]; i.dispatchEvent(new Event('input', {bubbles: true}));"
    uid = None
    try:
        signup(a, ADMIN3)
        ula = uniq("ula")
        signup(b, ula)
        new_note(b, "Many words", "first words")
        b.wait(pending + " === 0", 20, "the note is synced")
        uid = api_get(b, "/me")["user"]["id"]

        # No changes a day for her: her open page hears it at once.
        a.go(env.url + "settings/admin")
        person = f"[data-user='{ula.capitalize()}']"
        a.find(person, 15)
        a.click(f"{person} .limits-btn")
        a.js(choose, f"{person} .write-allowance .limit-kind", "max")
        a.find(f"{person} .write-allowance .limit-num", 5)
        a.js(number, f"{person} .write-allowance .limit-num", "0")
        a.click(f"{person} .save-allowances")
        a.wait(f"return !!document.querySelector(\"{person}\") && !document.querySelector(\"{person} .save-allowances\")", 10, "the limit is saved")
        b.keys(" and more")
        b.find(".held-banner", 15)
        check("as much as this server allows" in b.text(".held-banner"), "past their daily allowance, people are told, and from when their edits go")
        time.sleep(1)
        check(b.js(pending) > 0 and "Waiting" in b.text(".sync"), "edits are kept in the browser, not sent")
        b.shot("held-banner")

        # Administrators see who was turned away.
        a.click(".limited-toggle input")
        a.wait(f"return document.querySelectorAll('.admin-users .list-row').length === 1 && !!document.querySelector(\"{person}\")", 10, "only she is listed")
        check("by their daily allowance" in a.text(f"{person} .refused"), "administrators see how often the limits turned someone away, not what for")
        a.shot("admin-limited")

        # More room: the kept edits go out.
        a.click(f"{person} .limits-btn")
        a.js(choose, f"{person} .write-allowance .limit-kind", "default")
        a.click(f"{person} .save-allowances")
        a.wait(f"return !document.querySelector(\"{person} .save-allowances\")", 10, "the limit is saved")
        b.js("location.reload()")
        b.wait(pending + " === 0", 20, "the kept edits are sent")
        check(True, "with more room, kept edits are sent")

        # Suspended for a day: her page says until when, and keeps edits.
        a.click(f"{person} .suspend-btn")
        b.find_text(".held-banner", "suspended until", 15)
        a.wait(f"return !!document.querySelector(\"{person} .pill.suspended\")", 10, "the accounts list shows it")
        check("Suspended" in b.text(".sync"), "a suspended account is told so, and until when")
        b.shot("suspended-banner")
        a.click(f"{person} .suspend-btn")
        a.wait(f"return !document.querySelector(\"{person} .pill.suspended\")", 10, "lifted")
        b.js("location.reload()")
        b.wait("return !document.querySelector('.held-banner') && (document.querySelector('.sync')?.textContent || '').includes('Synced')", 20, "back")
        check(True, "lifted, everything works again")
        # Refused on purpose: her pushes and what her page asked while suspended.
        refused = ["status of 429"]
        check(all(any(r in m for r in refused) for m in severe_logs(a, b)), "no browser errors but what was refused on purpose")
    finally:
        # Other tests share this server.
        if uid:
            api_patch(a, f"/admin/users/{uid}", {"write_allowance": "default", "suspended_until": 0})
        a.close()
        b.close()


def test_device_code(env):
    """Approving a device sign-in shows when and from where it was asked for."""
    import urllib.parse, urllib.request
    a = Browser()
    try:
        signup(a, uniq("wes"))
        body = urllib.parse.urlencode({"client_name": "test laptop"}).encode()
        with urllib.request.urlopen(env.url + "api/v1/oauth/device_authorization", body) as r:
            code = json.load(r)["user_code"]
        a.go(env.url + "device?code=" + code)
        a.find_text(".alert", "test laptop", 10)
        origin = a.text(".device-origin")
        check("just now" in origin and "127.0.0.1" in origin, f"the code was requested just now from 127.0.0.1 ({origin})")
        a.click_el(a.find_text(".alert .btn", "Deny"))
        a.find_text(".alert", "Request denied.", 10)
        check(True, "denied")
    finally:
        a.close()


def test_app_sign_in(env):
    """An app's sign-in, confirmed in the browser (protocol.md §3, "Apps"):
    the page's own form reaches the server, and the browser goes back to the
    app's loopback address with a code that only the app's verifier swaps
    for a session. The identity provider's part is the server's tests'
    (crates/server/tests/oidc.rs); here the sign-in waiting for its
    confirmation is put in place as the provider's return leaves it."""
    import hashlib, http.server, secrets, threading, urllib.request

    def post_json(path, body):
        r = urllib.request.Request(env.url + path, json.dumps(body).encode(), method="POST",
                                   headers={"Content-Type": "application/json"})
        try:
            with urllib.request.urlopen(r) as resp:
                return resp.status, json.load(resp)
        except urllib.error.HTTPError as e:
            return e.code, None

    _, me = post_json("api/v1/auth/dev-login", {"username": uniq("una")})
    user = me["user"]["id"]

    # The app's loopback address (127.0.0.1, or [::1] where that can't be
    # had): what the browser brings back to it.
    came = []
    class Back(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path.startswith("/callback/"):  # not the browser's /favicon.ico
                came.append(self.path)
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"back in the app")
        def log_message(self, *a):
            pass
    class Back6(http.server.HTTPServer):
        address_family = socket.AF_INET6
    apps = []
    def listen(server, host):
        app = server((host, 0), Back)
        apps.append(app)
        threading.Thread(target=app.serve_forever, daemon=True).start()
        h = f"[{host}]" if ":" in host else host
        return f"http://{h}:{app.server_port}/callback/e2e"
    back = listen(http.server.HTTPServer, "127.0.0.1")

    def waiting_sign_in(b):
        """A sign-in waiting for this browser's confirmation; the app's verifier."""
        verifier = secrets.token_urlsafe(48)
        challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).decode().rstrip("=")
        cookie = "notekpr_a_" + secrets.token_urlsafe(32)
        server_db(env, "INSERT INTO app_sign_ins (token_hash, user_id, app_redirect, code_challenge, expires_at)"
                  " VALUES (?, ?, ?, ?, ?)", hashlib.sha256(cookie.encode()).digest(), user, back, challenge,
                  int(time.time() * 1000) + 600_000)
        cdp(b, "Network.setCookie", {"name": "notekpr_app", "value": cookie, "url": env.url + "api/v1/auth/oidc/app",
                                    "path": "/api/v1/auth/oidc", "httpOnly": True, "sameSite": "Lax"})
        b.go(env.url + "api/v1/auth/oidc/app")
        b.find_text("h1", "Sign in to the notekpr app?", 10)
        return verifier

    def came_back():
        end = time.time() + 10
        while not came and time.time() < end:
            time.sleep(0.1)

    b = Browser()
    try:
        b.go(env.url)
        waiting_sign_in(b)
        b.click_el(b.find_text("button.yes", "Continue"))
        came_back()
        check(came and came[0].startswith("/callback/e2e?code=notekpr_l_"),
              f"Continue: the browser goes back to the app with a one-time code ({b.js('return document.body.innerText')[:120]!r})")
        code = came.pop(0).split("code=", 1)[1]
        status, _ = post_json("api/v1/auth/exchange", {"code": code})
        check(status == 401, "the code alone, without the app's verifier, is refused (and used up)")

        verifier = waiting_sign_in(b)
        b.click_el(b.find_text("button.yes", "Continue"))
        came_back()
        code = came.pop(0).split("code=", 1)[1]
        status, session = post_json("api/v1/auth/exchange", {"code": code, "code_verifier": verifier})
        check(status == 200 and session["user"]["id"] == user, "the app's verifier swaps it for a session as that person")

        waiting_sign_in(b)
        b.click_el(b.find_text("button", "Cancel"))
        came_back()
        check(came and came[0] == "/callback/e2e?error=access_denied", "Cancel: back to the app, denied")

        came.clear()
        try:
            back = listen(Back6, "::1")
        except OSError:
            print("    (no IPv6 loopback here: skipping [::1])")
            return
        verifier = waiting_sign_in(b)
        b.click_el(b.find_text("button.yes", "Continue"))
        came_back()
        check(came and came[0].startswith("/callback/e2e?code=notekpr_l_"), "an app at [::1]: the same")
        status, _ = post_json("api/v1/auth/exchange", {"code": came.pop(0).split("code=", 1)[1], "code_verifier": verifier})
        check(status == 200, "and its verifier swaps the code for a session")
    finally:
        b.close()
        for app in apps:
            app.shutdown()
