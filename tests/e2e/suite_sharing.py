"""Browser tests: working together — editing at once, sharing vaults and
single notes, public notes, invitations, roles and owners. suite.py runs
them (TESTS)."""
import time

from common import (
    uniq, check, severe_logs, new_note, address, accept_invitation, share, invite,
    TO_ACCOUNT_SETTINGS, api_get, local_copy, server_db,
)
from wd import Browser, KEYS, editor_text, signup


# In the open sharing dialog: give the member named arguments[0] the role
# arguments[1].
SET_MEMBER_ROLE = """
const r = Array.from(document.querySelectorAll('.people .person')).find(r => r.textContent.includes(arguments[0]));
const s = r.querySelector('.member-role'); s.value = arguments[1]; s.dispatchEvent(new Event('change'));
"""


def test_collab(env):
    a, b = Browser(), Browser()
    try:
        an, bn = uniq("ann"), uniq("ben")
        signup(a, an)
        signup(b, bn)
        a.click(".vault-btn")
        a.click_el(a.find_text(".vault-menu button", "New vault"))
        a.type(".modal input", "Family")
        a.click(".modal button[type=submit]")
        a.find_text(".page-head h1", "Family", 15)
        a.click_el(a.find_text(".qa", "New note"))
        a.find(".note-title", 10)
        time.sleep(0.5)
        a.keys("Groceries" + KEYS["enter"])
        time.sleep(0.5)
        a.keys("- milk" + KEYS["enter"] + "eggs" + KEYS["enter"] + KEYS["enter"] + "Thanks!")
        time.sleep(0.8)
        check(a.js("return document.querySelector('.note-title').value") == "Groceries", "new note is titled from the title field")
        check(editor_text(a) == "- milk\n- eggs\n\nThanks!", "list continuation and list exit work")
        url = a.js("return location.pathname")
        share(a, ".sb-bottom button:nth-child(2)", bn, by=b)
        b.click(".vault-btn")
        b.find_text(".vault-menu button", "Family", 15)
        check(True, "a newly shared vault appears for the recipient without reloading")
        b.chord(KEYS["escape"])
        b.go(env.url.rstrip("/") + url)
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('Thanks!')", 20, "ben sees the note")
        check(True, "shared note decrypts for the second user")
        offers_share = "return Array.from(document.querySelectorAll(arguments[0] + ' button')).map(e => e.textContent).join('|')"
        b.js("Array.from(document.querySelectorAll('.tree-row')).find(r => r.textContent.trim() === 'Groceries').querySelector('.tree-more').click()")
        b.find(".tree-menu button", 5)
        in_tree = b.js(offers_share, ".tree-menu")
        b.chord(KEYS["escape"])
        b.click(".note-head button[title='More']")
        b.find(".note-head .menu button", 5)
        in_note = b.js(offers_share, ".note-head .menu")
        b.chord(KEYS["escape"])
        check("favorites" in in_tree and "Download" in in_note and "Share" not in in_tree + in_note,
              "only the owner is offered to share a note")
        vid = url.split('/')[2]
        log = api_get(b, f"/vaults/{vid}/log")
        check([e["body"]["kind"] for e in log["entries"]] == ["create", "require_signed", "add"],
              "the owner signed the vault's creation, the signature requirement and ben's addition")
        ch = api_get(b, f"/vaults/{vid}/changes?since=0")
        check(ch["updates"] and all(u.get("signature") for u in ch["updates"]),
              "every change is signed by its author")
        b.js("const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();")
        b.keys(KEYS["enter"] + "bread")
        a.wait("return document.querySelector('.ed').textContent.includes('bread')", 10, "alice sees ben's edit")
        a.js("const ed=document.querySelector('.ed'); ed.focus(); const r=document.createRange(); r.setStart(ed.firstChild.firstChild || ed.firstChild, 0); r.collapse(true); const s=getSelection(); s.removeAllRanges(); s.addRange(r);")
        a.keys("Shopping: ")
        b.wait("return document.querySelector('.ed').textContent.includes('Shopping: ')", 10, "ben sees alice's edit")
        time.sleep(1)
        check(editor_text(a) == editor_text(b), "both editors converge to identical text")
        # An IME composition that ends while a remote change is waiting must neither
        # kill the editor nor be applied at outdated offsets.
        a.js("document.querySelector('.ed').dispatchEvent(new CompositionEvent('compositionstart', {bubbles: true, data: ''}));")
        b.js("const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();")
        b.keys(" remote")
        time.sleep(2)
        check("remote" not in editor_text(a), "remote text waits while a composition is in progress")
        a.js("""
            const ed = document.querySelector('.ed');
            const n = document.createTreeWalker(ed.firstElementChild, NodeFilter.SHOW_TEXT).nextNode();
            n.data = 'かな' + n.data;
            ed.dispatchEvent(new InputEvent('input', {bubbles: true, isComposing: true, inputType: 'insertCompositionText', data: 'かな'}));
            ed.dispatchEvent(new CompositionEvent('compositionend', {bubbles: true, data: 'かな'}));
        """)
        a.wait("return document.querySelector('.ed').textContent.includes('remote')", 10, "remote text after the composition")
        b.wait("return document.querySelector('.ed').textContent.includes('かな')", 10, "the composition reaches ben")
        time.sleep(1)
        check(editor_text(a) == editor_text(b) and editor_text(a).startswith("かなShopping") and editor_text(a).endswith(" remote"),
              "a composition committed while remote text waited lands where it was typed")
        # A cancelled composition (no text) applies the waiting remote text.
        a.js("document.querySelector('.ed').dispatchEvent(new CompositionEvent('compositionstart', {bubbles: true, data: ''}));")
        b.js("const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();")
        b.keys(" again")
        time.sleep(2)
        a.js("document.querySelector('.ed').dispatchEvent(new CompositionEvent('compositionend', {bubbles: true, data: ''}));")
        a.wait("return document.querySelector('.ed').textContent.includes('remote again')", 10, "remote text after a cancelled composition")
        check(True, "remote text that waited for a cancelled composition is shown")
        # Remote edits don't scroll the page back to the caret.
        a.js("const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();"
             "const dt = new DataTransfer(); dt.setData('text/plain', '\\nfiller'.repeat(150)); ed.dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));")
        b.wait("return document.querySelector('.ed').textContent.endsWith('fillerfiller')", 10, "ben gets the long text")
        a.js("const ed=document.querySelector('.ed'); ed.focus(); const r=document.createRange(); r.setStart(ed.firstChild.firstChild || ed.firstChild, 0); r.collapse(true); const s=getSelection(); s.removeAllRanges(); s.addRange(r);")
        time.sleep(0.3)
        a.js("document.querySelector('.main').scrollTop = 1e6;")
        time.sleep(0.3)
        top = a.js("return document.querySelector('.main').scrollTop")
        b.js("const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();")
        b.keys(" last")
        a.wait("return document.querySelector('.ed').textContent.endsWith('filler last')", 10, "alice gets ben's edit")
        time.sleep(0.5)
        check(top > 500 and abs(a.js("return document.querySelector('.main').scrollTop") - top) < 5,
              "a remote edit doesn't scroll the page back to the caret")
        check(a.js("return document.querySelectorAll('.presence .avatar').length") >= 1, "collaborator presence is shown")
        check(a.js("return document.querySelectorAll('.rc').length") >= 1, "remote cursor is shown")
        a.shot("collab-alice")
        b.shot("collab-ben")
        check(not severe_logs(a, b), "no browser errors")
    finally:
        a.close()
        b.close()


DOC_EPOCH_1 = 0x8000_0001


def payload_epoch(b, payload):
    """Key epoch of a base64 ciphertext (bytes 1..5, big endian)."""
    return b.js("const s=atob(arguments[0]); return ((s.charCodeAt(1)<<24)>>>0) + (s.charCodeAt(2)<<16) + (s.charCodeAt(3)<<8) + s.charCodeAt(4);", payload)


def test_note_sharing(env):
    a, b = Browser(), Browser()
    end = "const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();"
    start = "const ed=document.querySelector('.ed'); ed.focus(); const r=document.createRange(); r.setStart(ed.firstChild.firstChild || ed.firstChild, 0); r.collapse(true); const s=getSelection(); s.removeAllRanges(); s.addRange(r);"
    try:
        an, bn = uniq("olga"), uniq("pete")
        signup(a, an)
        signup(b, bn)
        new_note(a, "Secret plans", "only for me")
        new_note(a, "Trip", "Pack sunscreen")
        path = a.js("return location.pathname")
        vid, nid = path.split("/")[2], path.split("/")[3]
        # The note has its own key from the start: none of it under the vault key.
        a.wait("return Object.keys(localStorage).filter(k => k.startsWith('notekpr.pending.') || k.startsWith('notekpr.newkeys.')).length === 0", 15, "olga's edits are sent")
        keys = None
        for _ in range(50):
            keys = api_get(a, f"/vaults/{vid}/keys")
            if keys and any(o["object_id"] == nid for o in keys["objects"]):
                break
            time.sleep(0.2)
        check(any(o["object_id"] == nid and o["epoch"] == DOC_EPOCH_1 for o in keys["objects"]) and keys["shared"] == [],
              "a new note gets its own private key")
        ch = api_get(a, f"/vaults/{vid}/objects/{nid}/changes?since=0")
        check(ch["updates"] and all(payload_epoch(a, u["payload"]) >= DOC_EPOCH_1 for u in ch["updates"]),
              "none of its content is under the vault key")
        # Share just this note with Pete: from the header, the note's "More"
        # menu or its "…" in the tree.
        a.click(".note-head button[title='Share this note']")
        a.find_text(".modal h2", "Trip", 10)
        a.chord(KEYS["escape"])
        a.click(".note-head button[title='More']")
        a.click_el(a.find_text(".note-head .menu button", "Share", 5))
        a.find_text(".modal h2", "Trip", 10)
        a.chord(KEYS["escape"])
        row = "Array.from(document.querySelectorAll('.tree-row')).find(r => r.textContent.trim() === 'Trip')"
        a.js(row + ".querySelector('.tree-more').click()")
        a.click_el(a.find_text(".tree-menu button", "Share", 5))
        a.find_text(".modal h2", "Trip", 10)
        check(True, "the header, the note's More menu and its menu in the tree all open sharing")
        a.type(".share-add input", address(bn))
        a.find(".invite-address", 10)
        a.click(".invite-address .btn.primary")
        a.find_text(".invited .person", address(bn), 10)
        b.find(".invitation-banner", 20)
        banner = b.js("return document.querySelector('.invitation-banner').textContent")
        check(an.capitalize() in banner and "a note" in banner and "Trip" not in banner,
              "the recipient is invited: who by, and that it's a note — not its name")
        accept_invitation(b)
        a.find_text(".people .person", bn.capitalize(), 30)
        check(True, "owner shares a single note: once Pete accepted, Olga's app adds him")
        a.shot("note-share-dialog")
        a.chord(KEYS["escape"])
        check(a.js("return document.querySelectorAll('.tree-row .shared-mark').length") == 1, "the tree marks the shared note")
        # Pete is told right away and finds it in the sidebar, even while working in his own vault.
        b.find_text(".toast", "shared “Trip” with you", 20)
        check(True, "the recipient is notified")
        b.click_el(b.find_text(".sb-link", "Trip", 10))
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('Pack sunscreen')", 20, "pete reads the note")
        check(b.js("return document.querySelector('.note-title').textContent") == "Trip", "the title is decrypted for the recipient")
        check(b.js("return location.pathname").startswith("/s/"), "the note opens as a shared note")
        ch = api_get(b, f"/vaults/{vid}/objects/{nid}/changes?since=0&snapshots=true")
        got = [x["payload"] for x in ch["updates"] + ch["snapshots"]]
        check(got and all(payload_epoch(b, p) > DOC_EPOCH_1 for p in got),
              "sharing started a fresh key: nothing from before reaches the recipient")
        check(api_get(a, f"/vaults/{vid}/keys")["shared"] == [nid], "the server lists the note as shared")
        b.click(".sb-search")
        b.find(".palette input", 5)
        b.keys("secret")
        time.sleep(0.4)
        check(b.js("return document.querySelectorAll('.palette-item').length") == 0, "the rest of the vault is not reachable")
        b.chord(KEYS["escape"])
        b.click(".vault-btn")
        b.click_el(b.find_text(".vault-menu button", "All vaults"))
        b.find_text(".card", "Trip", 10)
        check(True, "the home page lists it too")
        b.click_el(b.find_text(".sb-link", "Trip", 10))
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('Pack sunscreen')", 20, "pete reopens the note")
        # Live editing in both directions.
        b.js(end)
        b.keys(KEYS["enter"] + "and hats")
        a.wait("return document.querySelector('.ed').textContent.includes('and hats')", 10, "olga sees pete's edit")
        a.js(start)
        a.keys("Beach: ")
        b.wait("return document.querySelector('.ed').textContent.includes('Beach: ')", 10, "pete sees olga's edit")
        time.sleep(1)
        check(editor_text(a) == editor_text(b), "both editors converge")
        a.wait("return document.querySelectorAll('.presence .avatar').length >= 1", 10, "presence")
        b.wait("return document.querySelectorAll('.presence .avatar').length >= 1", 10, "presence")
        check(True, "both see each other on the note")
        b.shot("note-sharing-recipient")
        # Renaming updates the recipient's title (encrypted note metadata).
        a.js("const t=document.querySelector('.note-title'); t.focus(); t.select();")
        a.keys("Beach trip" + KEYS["enter"])
        b.wait("return document.querySelector('.note-title').textContent == 'Beach trip'", 10, "renamed title reaches pete")
        check(True, "renaming updates the recipient's title")
        # So does its icon, set from the note's menu.
        a.click(".note-head button[title='More']")
        a.click_el(a.find_text(".note-head .menu button", "Set icon", 5))
        a.find(".modal .icon-pick", 5)
        a.js("document.querySelector('.modal .emoji-btn[aria-label=\"🌍\"]').click()")
        b.wait("return (document.querySelector('.note-title-row .note-icon') || {}).textContent === '🌍'"
               " && Array.from(document.querySelectorAll('.sb-link')).some(e => e.textContent.includes('Beach trip') && (e.querySelector('.entry-icon') || {}).textContent === '🌍')",
               10, "the icon reaches pete")
        check(True, "and its icon, shown by the title and in Shared with me")
        # A reload restores the shared note.
        b.go(env.url.rstrip("/") + b.js("return location.pathname"))
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('and hats')", 20, "pete reloads")
        check(True, "the shared note reopens after a reload")
        time.sleep(3)
        copy = local_copy(b)
        check(any("~shares" in k and nid in k for k in copy["keys"]), "the recipient's browser keeps a copy of the shared note")
        check("Pack sunscreen" not in copy["text"] and "and hats" not in copy["text"], "the copy is encrypted")
        restored = [l.get("message", "") for l in b.logs() or [] if "shared note" in l.get("message", "") and "failed" in l.get("message", "")]
        check(not restored, "the copy is read and written without errors")
        # A new vault key renews the note's too, for whom it's shared with:
        # sealed to their KEM keys, a few notes at a time.
        pete = api_get(b, "/me")["user"]["id"]
        v_epoch = server_db(env, "SELECT key_epoch FROM vaults WHERE id = ?", vid)[0][0]
        n_epoch = server_db(env, "SELECT key_epoch FROM objects WHERE vault_id = ? AND id = ?", vid, nid)[0][0]
        server_db(env, "UPDATE vaults SET rotation_pending = 1 WHERE id = ?", vid)
        a.js("location.reload()")
        for _ in range(100):
            now = server_db(env, "SELECT key_epoch, rotation_pending FROM vaults WHERE id = ?", vid)[0]
            if now[0] != v_epoch and now[1] == 0:
                break
            time.sleep(0.2)
        check(now[0] == v_epoch + 1 and now[1] == 0, "the owner's app renews the vault's key when asked to")
        n_now = server_db(env, "SELECT key_epoch FROM objects WHERE vault_id = ? AND id = ?", vid, nid)[0][0]
        given = server_db(env, "SELECT envelope FROM object_keys WHERE vault_id = ? AND object_id = ? AND user_id = ? AND epoch = ?",
                          vid, nid, pete, n_now)
        check(n_now == n_epoch + 1 and given and given[0][0][0] == 2,
              "and the shared note's, its new key sealed to the recipient's KEM key")
        a.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('and hats')", 20, "olga's app reopens the note")
        a.js(start)
        a.keys("Sunny. ")
        b.wait("return document.querySelector('.ed').textContent.includes('Sunny. ')", 15, "pete gets olga's edit under the new key")
        check(True, "the recipient reads what's written under the new key")
        # Revoking removes access right away and renews the note's key.
        a.click(".note-head button[title^='Shared individually']")
        a.find(".people .person .icon-btn", 10)
        a.click(".people .person .icon-btn")
        a.answer()
        b.wait("return !location.pathname.startsWith('/s/')", 15, "pete loses access")
        check(b.js("return !Array.from(document.querySelectorAll('.card, .sb-link')).some(e => e.textContent.includes('Beach trip'))"),
              "revoking removes the note from the recipient's lists")
        b.find_text(".toast", "no longer shared", 5)
        check(True, "the recipient is told")
        time.sleep(1)
        check(not any("~shares" in k and nid in k for k in local_copy(b)["keys"]), "and its copy is deleted")
        a.find_text(".people p", "Not shared", 10)
        a.chord(KEYS["escape"])
        time.sleep(0.5)
        a.js(end)
        a.keys(KEYS["enter"] + "after revoke")
        time.sleep(2)
        a.go(env.url.rstrip("/") + path)
        a.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('after revoke')", 20, "olga's later edit")
        check(True, "the owner keeps editing with the renewed key")
        a.shot("note-sharing-owner")
        check(not severe_logs(a, b), "no browser errors")
    finally:
        a.close()
        b.close()


def test_public_notes(env):
    """A note made public: its link opens it in a browser that isn't signed
    in, with the picture it shows; the page follows the note; turned off,
    the link stops working."""
    a, c = Browser(), Browser()
    try:
        signup(a, uniq("rosa"))
        new_note(a, "Garden plan", "Tulips first" + KEYS["enter"])
        # A picture in it, pasted as the app takes files.
        a.js("""
            const png = Uint8Array.from(atob('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg=='), c => c.charCodeAt(0));
            const dt = new DataTransfer();
            dt.items.add(new File([png], 'bed.png', {type: 'image/png'}));
            document.querySelector('.ed').dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));
        """)
        a.wait("return document.querySelector('.ed').textContent.includes('![[bed.png]]')", 15, "the picture is embedded")
        a.wait("return Object.keys(localStorage).filter(k => k.startsWith('notekpr.pending.')).length === 0", 15, "the note is sent")
        a.click(".note-head button[title='Share this note']")
        a.find(".public-link .make-public", 10)
        a.click(".public-link .make-public")
        asked = a.answer()
        check("without an account" in asked and "comments" in asked, "making a note public says what anyone with the link gets")
        a.wait("return (document.querySelector('.public-address') || {}).value", 15, "the link")
        link = a.js("return document.querySelector('.public-address').value")
        a.shot("public-link-dialog")
        check("/p/" in link and "#" in link, "the link has the note's id and, after #, its key")
        a.chord(KEYS["escape"])
        a.find(".tree-item .public-mark", 10)
        check(True, "the tree marks the note as public")

        # Someone who isn't signed in anywhere: the link works at once.
        c.go(link)
        c.find_text(".public-title", "Garden plan", 20)
        check(True, "the link works as soon as it is handed out")
        c.wait("return document.querySelector('.public-note .reading').textContent.includes('Tulips first')", 15, "its text")
        c.wait("return !!document.querySelector('.public-note .reading img[src^=\"blob:\"]')", 15, "its picture, decrypted")
        check(not c.js("return document.querySelector('.sidebar, .auth, .login')"), "no sign-in and nothing of the app around it")
        c.shot("public-note")
        check(True, "anyone with the link reads the note and sees its picture")
        # Longer than the window, it scrolls (the app's own page doesn't:
        # its panes do).
        c.js("const d = document.createElement('div'); d.style.height = '3000px'; document.querySelector('.public-note').append(d); document.activeElement.blur()")
        c.chord(KEYS["end"])
        c.wait("return window.scrollY > 0", 5, "the page scrolled")
        check(True, "a note longer than the window scrolls")

        # The page follows the note.
        a.js("const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();")
        a.keys(KEYS["enter"] + "Then roses")
        def updated():
            # (The same address again only moves to its # part: reload.)
            c.js("location.reload()")
            c.find(".public-title", 20)
            return "Then roses" in (c.js("return document.querySelector('.public-note .reading').textContent") or "")
        deadline = time.time() + 30
        while not updated():
            if time.time() > deadline:
                raise AssertionError("the public page didn't follow the note")
            time.sleep(1)
        check(True, "a change shows on the public page within seconds")

        # Without the key, or turned off: nothing.
        c.go(link.split("#")[0])
        c.find_text(".public-message h1", "This link is incomplete", 15)
        check(True, "a link without its key says so")
        a.click(".note-head button[title^='Shared individually or public']")
        a.click(".public-link .turn-off-public")
        a.answer()
        a.find(".public-link .make-public", 10)
        c.go(link)
        c.js("location.reload()")
        c.find_text(".public-message h1", "There's nothing here", 15)
        check(True, "turned off, the link stops working")
        # (Reading a link turned off is a 404: how the page knows.)
        unexpected = [l for l in c.logs() or [] if l.get("level") == "SEVERE" and "/api/v1/public/" not in l.get("message", "")]
        check(not severe_logs(a) and not unexpected, "no browser errors")
    finally:
        a.close()
        c.close()


def test_invitations(env):
    """Sharing is by invitation: by address, whether or not it has an
    account; declining tells the owner nothing; once accepted, the owner's
    app adds them — at once, or when it next opens."""
    a, b = Browser(), Browser()
    try:
        an, bn = uniq("kim"), uniq("lou")
        signup(a, an)
        signup(b, bn)
        a.click(".vault-btn")
        a.click_el(a.find_text(".vault-menu button", "New vault"))
        a.type(".modal input", "Club")
        a.click(".modal button[type=submit]")
        a.find_text(".page-head h1", "Club", 15)
        a.click(".sb-bottom button:nth-child(2)")
        # Lou isn't someone Kim shares with: not suggested by name.
        a.type(".share-add input", bn[:3])
        time.sleep(1)
        check(a.js("return document.querySelectorAll('.found .person:not(.invite-address)').length") == 0,
              "people one doesn't share with aren't suggested")
        invite(a, bn + "x")
        invite(a, bn)
        rows = a.js("return Array.from(document.querySelectorAll('.invited .person')).map(r => r.textContent)")
        check(len(rows) == 2 and all("waiting for an answer" in r for r in rows),
              "an address with an account and one without look the same")
        a.shot("invited")
        # Lou declines: the banner goes; Kim's dialog doesn't change.
        b.find(".invitation-banner .decline-invitation", 20)
        b.shot("invitation-banner")
        b.click(".invitation-banner .decline-invitation")
        b.wait("return !document.querySelector('.invitation-banner')", 10, "the declined invitation goes")
        time.sleep(1.5)
        check(a.js("return Array.from(document.querySelectorAll('.invited .person')).filter(r => r.textContent.includes('waiting')).length") == 2,
              "declining tells the owner nothing")
        # Kim cancels it and invites again; Lou accepts while Kim is away.
        a.js("Array.from(document.querySelectorAll('.invited .person')).find(r => r.textContent.includes(arguments[0])).querySelector('.cancel-invitation').click()",
             address(bn))
        a.wait("return Array.from(document.querySelectorAll('.invited .person')).length === 1", 10, "the cancelled one goes")
        invite(a, bn)
        url = a.js("return location.href")
        a.go("about:blank")
        accept_invitation(b)
        b.find_text(".invitation-banner.accepted", "as soon as their app adds you", 15)
        check(True, "accepted while the owner is away: it waits for their app")
        a.go(url)
        b.wait("return !document.querySelector('.invitation-banner')", 30, "kim's app adds lou when it opens")
        b.click(".vault-btn")
        b.find_text(".vault-menu button", "Club", 15)
        b.chord(KEYS["escape"])
        check(True, "once added, the vault is there for them")
        # Now they share a vault: Lou is suggested by name.
        a.find(".ed .ln, .page-head", 20)
        a.click(".sb-bottom button:nth-child(2)")
        a.find_text(".people .person", bn.capitalize(), 15)
        a.chord(KEYS["escape"])
        a.click(".vault-btn")
        a.click_el(a.find_text(".vault-menu button", "New vault"))
        a.type(".modal input", "Book club")
        a.click(".modal button[type=submit]")
        a.find_text(".page-head h1", "Book club", 15)
        a.click(".sb-bottom button:nth-child(2)")
        a.type(".share-add input", bn[:3])
        a.find_text(".found .person", bn.capitalize(), 10)
        check("Invite" in a.js("return document.querySelector('.found .person .btn.primary').textContent"),
              "someone one shares with is suggested, and invited too")
        a.chord(KEYS["escape"])
        check(not severe_logs(a, b), "no browser errors")
    finally:
        a.close()
        b.close()


def test_note_recipient_never_added(env):
    """The server shares a note with someone on its own and asks the owner's
    app to renew the note's key: the new key goes only to whom the vault's
    membership log has the note shared with, never to them."""
    a, e = Browser(), Browser()
    try:
        signup(a, uniq("nora"))
        eve = uniq("eve")
        signup(e, eve)
        eve_id = api_get(e, "/me")["user"]["id"]
        new_note(a, "Plan", "only for the owner")
        a.wait("return Object.keys(localStorage).filter(k => k.startsWith('notekpr.pending.') || k.startsWith('notekpr.newkeys.')).length === 0",
               15, "the note and its key are sent")
        path = a.js("return location.pathname")
        vid, nid = path.split("/")[2], path.split("/")[3]
        server_db(env, "INSERT INTO object_shares (vault_id, object_id, user_id, role, added_at) VALUES (?, ?, ?, 'viewer', 0)",
                  vid, nid, eve_id)
        server_db(env, "UPDATE objects SET rotation_pending = 1 WHERE vault_id = ? AND id = ?", vid, nid)
        epoch = server_db(env, "SELECT key_epoch FROM objects WHERE vault_id = ? AND id = ?", vid, nid)[0][0]
        # The owner's app renews pending keys when it loads the vault.
        a.js("location.reload()")
        for _ in range(100):
            now = server_db(env, "SELECT key_epoch, rotation_pending FROM objects WHERE vault_id = ? AND id = ?", vid, nid)[0]
            if now[0] != epoch and now[1] == 0:
                break
            time.sleep(0.2)
        check(now[0] != epoch and now[1] == 0, "the owner's app renews the note's key when asked to")
        given = server_db(env, "SELECT COUNT(*) FROM object_keys WHERE vault_id = ? AND object_id = ? AND user_id = ?",
                          vid, nid, eve_id)[0][0]
        check(given == 0, "the person the server added gets no key: the log doesn't have the note shared with them")
        check(not severe_logs(a, e), "no browser errors")
    finally:
        a.close()
        e.close()


def test_note_key_without_owner_proof(env):
    """Someone a note is shared with takes its key only when the server
    shows that whoever gave it owns the vault: shown nothing, even for a key
    from the owner, the note isn't opened."""
    a, b = Browser(), Browser()
    try:
        bn = uniq("pia")
        signup(a, uniq("ola"))
        signup(b, bn)
        b_id = api_get(b, "/me")["user"]["id"]
        new_note(a, "Trip", "Pack sunscreen")
        path = a.js("return location.pathname")
        vid, nid = path.split("/")[2], path.split("/")[3]
        a.click(".note-head button[title='Share this note']")
        invite(a, bn, by=b)
        a.chord(KEYS["escape"])
        b.click_el(b.find_text(".sb-link", "Trip", 20))
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('Pack sunscreen')",
               20, "the recipient reads the note")
        # The server no longer says who signed giving them its key, so it
        # has no owner to show.
        server_db(env, "UPDATE object_keys SET signed_by = NULL WHERE vault_id = ? AND object_id = ? AND user_id = ?",
                  vid, nid, b_id)
        b.js("location.reload()")
        b.find_text(".empty", "didn't show that whoever gave you its key owns", 20)
        check(not b.js("return !!document.querySelector('.ed')"), "without an owner proof the note isn't opened")
        check(not severe_logs(a, b), "no browser errors")
    finally:
        a.close()
        b.close()


def test_vault_admins(env):
    """Editors move notes to the trash; the owner and admins delete for good."""
    a, b = Browser(), Browser()
    buttons = "return Array.from(document.querySelectorAll(arguments[0])).map(e => e.textContent.trim())"
    try:
        an, bn = uniq("rita"), uniq("sam")
        signup(a, an)
        signup(b, bn)
        new_note(a, "Old plan", "outdated")
        path = a.js("return location.pathname")
        vid = path.split("/")[2]
        share(a, ".sb-bottom button:nth-child(2)", bn, by=b)
        b.go(env.url.rstrip("/") + path)
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('outdated')", 20, "sam sees the note")
        # Sam, an editor, trashes it: he can restore it, not delete it for good.
        b.click(".note-head .tb-drop .icon-btn")
        b.click_el(b.find_text(".menu button", "Move to trash"))
        time.sleep(0.6)
        b.click_el(b.find_text(".sb-link", "Trash"))
        b.find_text(".list-row .btn", "Restore", 10)
        check("Delete forever" not in b.js(buttons, ".list-row .btn") and "Empty trash" not in b.js(buttons, ".page-head .btn"),
              "an editor isn't offered to delete for good")
        check("owner and its admins" in b.text(".trash-admins"), "the trash says who can")
        b.click(".sb-label button[title='Vault settings']")
        b.find(".modal .settings-grid", 5)
        check(not b.js("return !!document.querySelector('.activity-log')"), "nor the activity log")
        b.chord(KEYS["escape"])
        # Rita makes him an admin; agents and single notes aren't offered it.
        a.click(".sb-bottom button:nth-child(2)")
        a.find_text(".people .person", bn.capitalize(), 10)
        check("Admin" in a.js(buttons, ".share-add select option"), "people can be added as admins")
        a.js(SET_MEMBER_ROLE, bn.capitalize(), "admin")
        time.sleep(1)
        a.chord(KEYS["escape"])
        b.wait("return Array.from(document.querySelectorAll('.list-row .btn')).some(e => e.textContent === 'Delete forever')", 15,
               "sam is offered to delete for good")
        check(not b.js("return !!document.querySelector('.trash-admins')"), "made an admin, sam can delete for good, without reloading")
        log = api_get(b, f"/vaults/{vid}/log")
        last = log["entries"][-1]["body"]
        check(last["kind"] == "role" and last["role"] == "admin", "the owner signed sam's new role")
        b.click_el(b.find_text(".list-row .btn", "Delete forever"))
        # It deletes: Cancel has the focus, so Enter cancels.
        b.find(".ask .ask-no", 10)
        b.wait("return getComputedStyle(document.querySelector('.ask-back')).opacity === '1'", 5, "the question to fade in")
        check(b.js("return document.activeElement === document.querySelector('.ask .ask-no')"), "a question that deletes starts on Cancel")
        b.chord(KEYS["enter"])
        b.wait("return !document.querySelector('.ask')", 5, "the question to go")
        check(b.js("return Array.from(document.querySelectorAll('.list-row .btn')).some(e => e.textContent === 'Delete forever')"),
              "Enter there cancels: nothing is deleted")
        b.click_el(b.find_text(".list-row .btn", "Delete forever"))
        b.answer()
        b.wait("return document.querySelector('.page-body').textContent.includes('The trash is empty.')", 10, "sam's trash is empty")
        a.click_el(a.find_text(".sb-link", "Trash"))
        a.wait("return document.querySelector('.page-body').textContent.includes('The trash is empty.')", 10, "rita's trash is empty")
        check(True, "the note is gone for everyone")
        b.click(".sb-label button[title='Vault settings']")
        b.click(".modal .activity-log")
        b.wait("return Array.from(document.querySelectorAll('.audit-row code')).some(e => e.textContent === 'object.purge')", 10, "the purge in the activity log")
        check(not b.js("return Array.from(document.querySelectorAll('.modal .settings-grid .btn')).some(e => e.textContent.includes('People'))"),
              "an admin sees the activity log, but people and settings stay the owner's")
        b.shot("vault-admin-settings")
        check(not severe_logs(a, b), "no browser errors")
    finally:
        a.close()
        b.close()


def test_owners(env):
    """A vault can have several owners, all equal; the last one stays, also
    when deleting their account."""
    a, b = Browser(), Browser()
    try:
        an, bn = uniq("nora"), uniq("omar")
        signup(a, an)
        signup(b, bn)
        new_note(a, "Groceries", "milk")
        path = a.js("return location.pathname")
        vid = path.split("/")[2]
        share(a, ".sb-bottom button:nth-child(2)", bn, by=b)

        # Shared, with one owner: its home page suggests another owner, until
        # she says she knows what not having one means — on every device.
        a.go(f"{env.url.rstrip('/')}/v/{vid}")
        a.find(".owner-hint", 20)
        a.shot("owner-hint")
        a.click(".owner-hint-dismiss")
        a.find(".owner-hint-hide", 5)
        check(a.js("return document.querySelector('.owner-hint-hide').disabled"), "hiding the hint asks to acknowledge what it means first")
        a.click(".owner-hint-ack")
        a.click(".owner-hint-hide")
        a.wait("return !document.querySelector('.owner-hint')", 5, "the hint goes")
        time.sleep(2.5)  # settings are saved 1.5 s after a change
        a.js("location.reload()")
        a.find(".quick-actions", 20)
        time.sleep(1.5)
        check(not a.js("return !!document.querySelector('.owner-hint')"), "and stays hidden")

        # Her account can't go before the vault is someone else's too, or
        # deleted.
        a.js(TO_ACCOUNT_SETTINGS)
        a.click(".delete-account")
        a.find(".last-owner .last-owner-vault", 10)
        a.type(".delete-confirm", "delete")
        check(a.js("return document.querySelector('.delete-account-now').disabled"),
              "the last owner of a shared vault can't delete her account")
        a.shot("delete-account-last-owner")
        # From there: make someone owner.
        a.click(".last-owner-vault .btn")
        a.find_text(".people .person", bn.capitalize(), 10)
        # Asked in the app's own dialog, over the Share dialog: Escape keeps
        # what it was, Cancel too, and the Share dialog stays.
        role = ("return Array.from(document.querySelectorAll('.people .person')).find(r => r.textContent.includes(arguments[0]))"
                ".querySelector('.member-role').value")
        a.js(SET_MEMBER_ROLE, bn.capitalize(), "owner")
        a.find(".ask .ask-yes", 10)
        check(a.js("return document.querySelector('.ask').getAttribute('role')") == "alertdialog"
              and "an owner?" in a.js("return document.querySelector('.ask h2').textContent")
              and a.js("return document.querySelector('.ask .ask-yes').textContent") == "Make owner"
              and a.js("return document.activeElement === document.querySelector('.ask .ask-yes')"),
              "making an owner asks in the app's own dialog, its button saying what it does")
        a.wait("return getComputedStyle(document.querySelector('.ask-back')).opacity === '1'", 5, "the question to fade in")
        a.shot("ask-make-owner")
        a.chord(KEYS["escape"])
        a.wait("return !document.querySelector('.ask')", 5, "the question to go")
        check(a.js(role, bn.capitalize()) == "editor" and a.js("return !!document.querySelector('.modal .people')"),
              "Escape keeps the role, and the Share dialog stays open")
        a.js(SET_MEMBER_ROLE, bn.capitalize(), "owner")
        a.answer(yes=False)
        check(a.js(role, bn.capitalize()) == "editor" and a.js("return !!document.querySelector('.modal .people')"),
              "so does Cancel")
        a.js(SET_MEMBER_ROLE, bn.capitalize(), "owner")
        a.answer()
        end = time.time() + 10
        while api_get(a, f"/vaults/{vid}/log")["entries"][-1]["body"]["kind"] != "make_owner" and time.time() < end:
            time.sleep(0.3)
        check(api_get(a, f"/vaults/{vid}/log")["entries"][-1]["body"]["kind"] == "make_owner", "making an owner is signed in the log")
        a.chord(KEYS["escape"])

        # Owners are equal: Omar may leave or delete it, and so may Nora.
        b.go(env.url.rstrip("/") + path)
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('milk')", 20, "omar opens the note")
        b.click(".sb-label button[title='Vault settings']")
        b.find(".modal .leave-vault", 10)
        check(b.js("return !!document.querySelector('.modal .delete-vault')"), "a second owner may leave or delete the vault")
        b.chord(KEYS["escape"])
        a.js(TO_ACCOUNT_SETTINGS)
        a.click(".delete-account")
        a.find(".delete-what", 10)
        # (textContent: WebDriver's text is empty while the dialog fades in)
        check(not a.js("return !!document.querySelector('.last-owner')")
              and "you own with others" in a.js("return document.querySelector('.delete-what').textContent"),
              "with another owner, deleting her account would leave the vault to him")
        a.chord(KEYS["escape"])

        # Nora leaves: the vault is Omar's, and still checks out for him —
        # its membership history starts with her.
        a.go(env.url.rstrip("/") + path)
        a.find(".sb-label button[title='Vault settings']", 20)
        a.click(".sb-label button[title='Vault settings']")
        a.click(".modal .leave-vault")
        a.answer()
        a.wait("return !Array.from(document.querySelectorAll('.sb-tree, .page-body')).some(e => e.textContent.includes('Groceries'))", 15, "nora left")
        b.js("location.reload()")
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('milk')", 20, "omar's vault still opens")
        check(not b.js("return document.body.innerText.includes('Security warning')"), "its log verifies after its creator left")
        b.click(".sb-label button[title='Vault settings']")
        b.find(".modal .delete-vault", 10)
        check(not b.js("return !!document.querySelector('.modal .leave-vault')"), "the last owner can't leave")
        check(not severe_logs(a, b), "no browser errors")
    finally:
        a.close()
        b.close()
