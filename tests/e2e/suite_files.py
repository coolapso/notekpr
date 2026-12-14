"""Browser tests: attachments, export and import (Notion's too), moving
notes to another vault. suite.py runs them (TESTS)."""
import base64, os, time, urllib.request

from common import HERE, uniq, check, severe_logs, new_note, CAPTURE_DOWNLOADS, TO_ACCOUNT_SETTINGS, api_get
from wd import Browser, KEYS, editor_text, signup


def test_attachments(env):
    b = Browser()
    try:
        signup(b, uniq("pia"))
        new_note(b, "Photos", "Look:" + KEYS["enter"])
        # Paste a tiny PNG: the editor uploads it encrypted and embeds it.
        b.js("""
            const png = Uint8Array.from(atob('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg=='), c => c.charCodeAt(0));
            const dt = new DataTransfer();
            dt.items.add(new File([png], 'dot.png', {type: 'image/png'}));
            document.querySelector('.ed').dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));
        """)
        b.wait("return document.querySelector('.ed').textContent.includes('![[dot.png]]')", 15, "embed inserted")
        check(True, "pasted image is uploaded and embedded")
        b.js("document.querySelector('.note-title').focus()")
        b.wait("return !!document.querySelector('.ed .w img[src^=\"blob:\"]')", 15, "image preview")
        check(True, "embedded image is decrypted and previewed inline")
        check("attachments" in b.js("return Array.from(document.querySelectorAll('.tree-item .name')).map(e=>e.textContent).join(' ')"), "attachment is filed under attachments/ in the tree")
        # Anything that could run as a page of this origin (SVG, HTML) is
        # never shown here nor opened in a tab: it is downloaded.
        catch_opening = """
            window.__opened = []; window.__downloads = [];
            window.open = (u, t, f) => { window.__opened.push([String(u), String(f)]); return null; };
            const click = HTMLAnchorElement.prototype.click;
            HTMLAnchorElement.prototype.click = function () { if (this.download) { window.__downloads.push(this.download); } else { click.call(this); } };
        """
        b.js(catch_opening + """
            const ed = document.querySelector('.ed'); ed.focus(); const s = getSelection(); s.selectAllChildren(ed); s.collapseToEnd();
            const dt = new DataTransfer();
            dt.items.add(new File(['<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>'], 'pic.svg', {type: 'image/svg+xml'}));
            ed.dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));
        """)
        b.wait("return document.querySelector('.ed').textContent.includes('[[pic.svg]]')", 15, "svg embed inserted")
        # A video, pasted on a line of its own, is embedded and plays where it is.
        with open(os.path.join(HERE, "../../scripts/demo-files/lisbon-sunset.webm"), "rb") as f:
            clip = base64.b64encode(f.read()).decode()
        to_end = "const ed = document.querySelector('.ed'); ed.focus(); const s = getSelection(); s.selectAllChildren(ed); s.collapseToEnd();"
        b.js(to_end)
        b.keys(KEYS["enter"])
        b.js("""
            const clip = Uint8Array.from(atob(arguments[0]), c => c.charCodeAt(0));
            const dt = new DataTransfer();
            dt.items.add(new File([clip], 'sunset.webm', {type: 'video/webm'}));
            document.querySelector('.ed').dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));
        """, clip)
        b.wait("return document.querySelector('.ed').textContent.includes('![[sunset.webm]]')", 15, "video embed inserted")
        check(True, "a pasted video is uploaded and embedded")
        b.js(to_end)
        b.keys(KEYS["enter"] + "- [ ] seen it")
        b.js("document.querySelector('.note-title').focus()")
        b.wait("const v = document.querySelector('.ed .w video[src^=\"blob:\"]'); return !!v && v.readyState >= 1 && Math.round(v.duration) == 6", 15, "editor player")
        check(b.js("return document.querySelector('.ed .w video').controls"), "the editor shows a player for the decrypted video")
        # The player's keys are its own: Ctrl+B there doesn't make the note bold.
        before = editor_text(b)
        check(b.js("const v = document.querySelector('.ed .w video'); v.focus(); return document.activeElement === v"), "a player takes the focus")
        b.chord(KEYS["ctrl"], "b")
        time.sleep(0.3)
        check(editor_text(b) == before, "keys pressed in a player don't edit the note")
        # A file opens on its own page, in the app: what it shows, and the
        # notes using it.
        time.sleep(0.5)
        if "dot.png" not in b.js("return Array.from(document.querySelectorAll('.tree-item .name')).map(e=>e.textContent).join(' ')"):
            b.click_el(b.find_text(".tree-item", "attachments", 10))
        b.click_el(b.find_text(".tree-item", "dot.png", 10))
        b.wait("const i = document.querySelector('.attachment-page .att-preview img[src^=\"blob:\"]'); return !!i && i.naturalWidth > 0", 15, "the picture's page")
        check(b.js("return document.querySelector('.attachment-page .note-title').value") == "dot.png", "a picture opens on a page of its own, with its name")
        check(b.find_text(".att-used .list-row", "Photos", 10) is not None, "its page lists the notes using it")
        b.click_el(b.find_text(".tree-item", "pic.svg", 10))
        b.wait("return !!document.querySelector('.attachment-page .att-card')", 15, "the SVG's page")
        check(not b.js("return !!document.querySelector('.att-preview img')"), "an SVG isn't shown on its page")
        b.click_el(b.find_text(".att-card button", "Download", 5))
        b.wait("return window.__downloads.includes('pic.svg')", 15, "svg downloaded")
        check(b.js("return window.__opened.length") == 0, "an SVG attachment is downloaded, never opened as a page")
        b.click_el(b.find_text(".tree-item", "sunset.webm", 10))
        b.wait("const v = document.querySelector('.attachment-page video.att-view[src^=\"blob:\"]'); return !!v && v.readyState >= 1 && v.controls", 15, "the video's page")
        check(True, "a video plays on its page")
        b.click_el(b.find_text(".att-used .list-row", "Photos", 10))
        b.wait("return document.querySelector('.note-title') && document.querySelector('.note-title').value === 'Photos' && !!document.querySelector('.ed')", 15, "back to the note")
        check(True, "Used in opens the note")
        b.click(".seg button[title^='Reading']")
        b.wait("return !!document.querySelector('.reading img.att[src^=\"blob:\"]')", 15, "reading view image")
        check(True, "reading view shows the decrypted image")
        b.wait("const v = document.querySelector('.reading video.att[src^=\"blob:\"]'); return !!v && v.readyState >= 1", 15, "reading view player")
        # A new rendering (a task ticked) keeps the player, playing.
        b.js("window.__v = document.querySelector('.reading video.att'); __v.muted = true; __v.playbackRate = 0.5; __v.play();")
        b.wait("return !__v.paused && __v.currentTime > 0.3", 10, "video playing")
        b.click(".reading input.task")
        b.wait("return document.querySelector('.reading input.task').checked", 10, "task ticked")
        time.sleep(0.5)
        check(b.js("return document.querySelector('.reading video.att') === __v && !__v.paused && __v.currentTime > 0.3"),
              "the reading view's player keeps playing through a new rendering")
        # Opened in the reading view, the note's files are asked for by the (hidden) editor
        # too, at the same time: the reading view gets them from that load.
        b.go(b.js("return location.href").rsplit("/", 1)[0])
        b.find(".tree-item", 20)
        time.sleep(1.5)
        b.click_el(b.find_text(".tree-item", "Photos", 10))
        b.wait("const i = document.querySelector('.reading img.att'), v = document.querySelector('.reading video.att'); return !!i && i.naturalWidth > 0 && !!v && v.readyState >= 1", 20, "reading view after a reload")
        check(True, "a note opened in the reading view shows its picture and video")
        b.js(catch_opening)
        check(not severe_logs(b), "no browser errors")
        # Signing out revokes the decrypted attachments' blob URLs.
        blob = b.js("return document.querySelector('.reading img.att').src")
        def blob_loads():
            b.js("window.__img = null; const i = new Image(); i.onload = () => window.__img = 'ok'; i.onerror = () => window.__img = 'gone'; i.src = arguments[0];", blob)
            b.wait("return window.__img !== null", 10, "image load attempt")
            return b.js("return window.__img") == "ok"
        check(blob_loads(), "the decrypted image is a readable blob while signed in")
        b.js("history.pushState(null, '', '/settings/account'); dispatchEvent(new PopStateEvent('popstate'));")
        b.click(".export-account")
        b.wait("return window.__downloads.some(n => n.startsWith('notekpr ') && n.endsWith('.zip'))", 15, "export downloaded")
        check(True, "account settings export the vaults as a .zip")
        b.wait("return (document.querySelector('.app-version')?.textContent || '').includes('the server:')", 10, "the versions")
        version = api_get(b, "/info")["version"]
        check(b.text(".app-version") == f"This app: {version} · the server: {version}", "account settings say which version the app and the server are")
        check(b.js("const a = document.querySelector('.licenses-link'); return a.getAttribute('href') === '/licenses.html' && a.target === '_blank'"),
              "account settings link the licences page, in a tab of its own")
        with urllib.request.urlopen(env.url + "licenses.html", timeout=10) as r:
            page = r.read().decode()
        check(f"This is notekpr {version}." in page and "AGPL-3.0-or-later" in page and "@VERSION@" not in page,
              "the licences page opens without signing in and says its version")
        b.wait("return !document.querySelector('.toast')", 15, "the export's notices gone")
        b.click_el(b.find_text(".settings-body button", "Sign out", 10))
        b.find(".dev-box input", 15)
        check(not blob_loads(), "signing out revokes decrypted attachment URLs")
    finally:
        b.close()


def test_attachments_beside_notes(env):
    """A note's files go to attachments/ in its folder; moved, it takes along
    those only it uses (they still show), not those another note uses too."""
    b = Browser()
    row = "Array.from(document.querySelectorAll('.tree-row')).find(r => r.textContent.trim() === arguments[0])"
    to_end = "const ed = document.querySelector('.ed'); ed.focus(); const s = getSelection(); s.selectAllChildren(ed); s.collapseToEnd();"
    paste_pngs = to_end + """
        const png = Uint8Array.from(atob('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg=='), c => c.charCodeAt(0));
        const dt = new DataTransfer();
        for (const name of arguments[0]) dt.items.add(new File([png], name, {type: 'image/png'}));
        ed.dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));
    """
    paste_text = to_end + """
        const dt = new DataTransfer();
        dt.setData('text/plain', arguments[0]);
        ed.dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));
    """
    def note_in(folder, title):
        b.js(row + ".querySelector('.tree-more').click()", folder)
        b.click_el(b.find_text(".tree-menu button", "New note here", 5))
        b.wait("return document.activeElement === document.querySelector('.note-title')", 10, "a new note")
        b.keys(title + KEYS["enter"])
        b.wait("return document.querySelector('.note-title').value === arguments[0]", 10, "its title", title)
        time.sleep(0.4)
    def open_file(name):
        b.click_el(b.find_text(".tree-item", name, 10))
        b.wait("return document.querySelector('.attachment-page .note-title')?.value === arguments[0]", 10, "its page", name)
        return b.js("return document.querySelector('.attachment-page .crumbs').textContent")
    def expand(name, level):
        b.wait("const r = " + row + "; return !!r && r.getAttribute('aria-level') === arguments[1]", 10, f"{name} at level {level}", name, str(level))
        if b.js("return " + row + ".getAttribute('aria-expanded')", name) != "true":
            b.js(row + ".querySelector('.tree-item').click()", name)
    try:
        signup(b, uniq("att"))
        b.click(".sb-actions button[title='New folder']")
        b.type(".modal input", "Trips")
        b.click(".modal button[type=submit]")
        b.wait("return !!" + row, 10, "the folder", "Trips")
        note_in("Trips", "Lisbon")
        b.js(paste_pngs, ["sunset.png", "map.png"])
        b.wait("return document.querySelector('.ed').textContent.includes('![[map.png]]')", 15, "the pictures' links")
        check(editor_text(b) == "![[sunset.png]]\n![[map.png]]", "both are linked, each on a line")
        expand("attachments", 2)
        check(open_file("sunset.png") == "My notes / Trips / attachments", "a file added to a note goes to attachments/ in the note's folder")
        # Porto shows the map too.
        note_in("Trips", "Porto")
        b.js(paste_text, "The same map:\n![[map.png]]")
        b.js("document.querySelector('.note-title').focus()")
        b.wait("return !!document.querySelector('.ed .w img[src^=\"blob:\"]')", 15, "Porto shows the map")
        check(open_file("map.png") == "My notes / Trips / attachments", "the map stays where it was")
        b.find_text(".att-used .list-row", "Porto", 10)
        check(b.js("return Array.from(document.querySelectorAll('.att-used .list-row .ua-title')).map(e => e.textContent)") == ["Lisbon", "Porto"],
              "the file's page says which notes use it")
        b.shot("attachment-page")
        # Lisbon moves to the top: its own picture goes along, the map stays.
        b.click_el(b.find_text(".att-used .list-row", "Lisbon", 10))
        b.wait("return document.querySelector('.note-title')?.value === 'Lisbon' && !!document.querySelector('.ed')", 10, "Lisbon")
        b.click(".note-head .tb-drop button[title='More']")
        b.click_el(b.find_text(".note-head .menu button", "Move to…", 5))
        b.click_el(b.find_text(".modal .list-row", "(vault root)", 5))
        b.find_text(".toast", "with its attachment", 10)
        check(True, "moved, it says its attachment went along")
        check(editor_text(b).count("![[sunset.png]]") == 1 and "![[map.png]]" in editor_text(b), "its links are as they were")
        b.js("document.querySelector('.note-title').focus()")
        b.wait("return document.querySelectorAll('.ed .w img[src^=\"blob:\"]').length === 2", 15, "both pictures")
        check(True, "the note still shows both pictures")
        expand("attachments", 1)
        check(open_file("sunset.png") == "My notes / attachments", "its own picture went along, to attachments/ beside it")
        check(open_file("map.png") == "My notes / Trips / attachments", "the map Porto uses too stayed")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


# The next file picker the page opens gets this file (name, base64 bytes).
CHOOSE_FILE = """
const bytes = Uint8Array.from(atob(arguments[1]), c => c.charCodeAt(0));
window.__file = new File([bytes], arguments[0], {type: 'application/zip'});
const click = HTMLInputElement.prototype.click;
HTMLInputElement.prototype.click = function () {
  if (this.type !== 'file' || !window.__file) return click.call(this);
  const dt = new DataTransfer();
  dt.items.add(window.__file);
  this.files = dt.files;
  this.dispatchEvent(new Event('change'));
};
"""


def test_export_import(env):
    """Moving to another server by export and import: the vaults chosen and
    the quick notes in one .zip, brought back on another account."""
    a, b = Browser(), Browser()
    vaults = "return Array.from(document.querySelectorAll('.export-choice .export-vault')).map(i => i.closest('label').textContent)"
    try:
        signup(a, uniq("ivy"))
        new_note(a, "Packing", "socks and boots")
        a.click(".vault-btn")
        a.click_el(a.find_text(".vault-menu button", "New vault"))
        a.type(".modal input", "Secret")
        a.click(".modal button[type=submit]")
        a.find_text(".page-head h1", "Secret", 15)
        new_note(a, "Hidden", "not exported")
        a.js("const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();")
        a.chord(KEYS["alt"], "q")
        a.wait("return /^\\d{4}-/.test((document.querySelector('.note-title') || {}).value || '')", 10, "a quick note")
        a.keys("Call mum")
        a.wait("return Object.keys(localStorage).filter(k => k.startsWith('notekpr.pending.') && localStorage.getItem(k) !== '[]').length === 0", 20, "synced")
        a.js(TO_ACCOUNT_SETTINGS)
        a.find(".export-account", 10)
        check(a.js("return document.querySelectorAll('.export-choice input:checked').length") == 3,
              "every vault and the quick notes are ticked for export")
        a.js("Array.from(document.querySelectorAll('.export-choice label')).find(l => l.textContent.includes('Secret')).querySelector('input').click()")
        a.js(CAPTURE_DOWNLOADS)
        a.click(".export-account")
        a.wait("return window.__download !== null", 20, "the export")
        name, data = a.js("return window.__download")
        check(name.startswith("notekpr ") and name.endswith(".zip"), "the vaults chosen and the quick notes go into one .zip")
        a.shot("export-choice")

        # Another account — as on another server — imports it.
        signup(b, uniq("ivo"))
        b.js(TO_ACCOUNT_SETTINGS)
        b.find(".import-account", 10)
        b.js(CHOOSE_FILE, name, data)
        b.click(".import-account")
        b.answer(timeout=20)
        b.find_text(".toast", "Imported 1 vault", 30)
        b.wait("return Array.from(document.querySelectorAll('.export-choice .export-vault')).length === 2", 10, "the new vault listed")
        names = b.js(vaults)
        check(any("My notes 2" in n for n in names) and not any("Secret" in n for n in names),
              "the vault chosen comes back (a name already taken gets a number), the other doesn't")
        b.click(".vault-btn")
        b.click_el(b.find_text(".vault-menu button", "My notes 2"))
        b.click_el(b.find_text(".tree-item", "Packing", 15))
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('socks and boots')", 15, "the note")
        check(True, "with its notes")
        b.click(".sb-quick .sb-link")
        b.wait("return Array.from(document.querySelectorAll('.qn-card .nc-snip')).some(e => e.textContent.includes('Call mum'))", 15, "the quick note")
        check(True, "the quick notes join that account's")
        check(not severe_logs(a, b), "no browser errors")
    finally:
        a.close()
        b.close()


def notion_export():
    """A database exported from Notion as HTML, laid out and written as
    Notion does: its page, its CSV, a row with a database of its own."""
    import io, zipfile
    def uid(n):
        h = f"{n:032x}"
        return f"{h[:8]}-{h[8:12]}-{h[12:16]}-{h[16:20]}-{h[20:]}"
    def page(n, icon, title, props, body):
        icon_attr = f' data-notion-page-icon="{icon}"' if icon else ""
        return (f'<html><head><meta charset="utf-8"/><style>p {{ x: 1 }}</style></head><body>'
                f'<article id="{uid(n)}" class="page sans"{icon_attr}><header><h1 class="page-title">{title}</h1>'
                f'<table class="properties"><tbody>{props}</tbody></table></header>'
                f'<div class="page-body">{body}</div></article></body></html>')
    def prop(kind, name, cell):
        return f'<tr class="property-row property-row-{kind}"><th>{name}</th><td>{cell}</td></tr>'
    def rows(columns, items):
        head = "".join(f"<th>{c}</th>" for c in columns)
        body = "".join(f'<tr id="{uid(n)}"><td class="cell-title"><a href="x.html" data-notion-page-id="{uid(n)}">{t}</a></td></tr>'
                       for n, t in items)
        return f'<table class="collection-content"><thead><tr>{head}</tr></thead><tbody>{body}</tbody></table>'
    def status(name, color):
        return prop("status", "Status", f'<span class="status-value select-value-color-{color}"><div class="status-dot"></div>{name}</span>')
    entry = ('<h2>To do</h2>'
             f'<div id="{uid(5)}" class="collection-content"><h4 class="collection-title">Today</h4>'
             f'{rows(["Name"], [(6, "Write tests"), (7, "Buy milk")])}</div>'
             f'<p>Planned in <a href="https://app.notion.com/p/Week-18-{9:032x}" data-notion-page-id="{uid(9)}">Week 18</a>.</p>')
    files = {
        f"Journal {1:032x}.html": page(1, "📓", "Journal", "", f'<div class="collection-content-wrapper">{rows(["Name"], [(2, "@May 2, 2023")])}</div>'),
        f"Journal {1:032x}.csv": "﻿Name,Tags\n\"@May 2, 2023 \",Daily\n",
        f"Journal/@May 2, 2023 {2:032x}.html": page(2, "🤖", '<time datetime="2023-05-02">@May 2, 2023</time> ',
                                                      prop("multi_select", "Tags", '<span class="selected-value">Daily</span>'), entry),
        f"Journal/@May 2, 2023/Today {5:032x}.csv": "Name,Status\nWrite tests,Done\nBuy milk,Not started\n",
        f"Journal/@May 2, 2023/Today/Write tests {6:032x}.html": page(6, "", "Write tests", status("Done", "green"), "<p>Run them twice</p>"),
        f"Journal/@May 2, 2023/Today/Buy milk {7:032x}.html": page(7, "", "Buy milk", status("Not started", "default"), ""),
    }
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        for name, text in files.items():
            z.writestr(name, text)
    return base64.b64encode(buf.getvalue()).decode()


def test_notion_import(env):
    """Importing from Notion: what an export holds is shown before it comes
    in, into a folder of its own; the same export again brings nothing new."""
    b = Browser()
    items = "return Array.from(document.querySelectorAll('.notion-item')).map(l => l.textContent)"
    try:
        signup(b, uniq("nia"))
        b.click(".vault-btn")
        b.click_el(b.find_text(".vault-menu button", "New vault"))
        b.type(".modal input", "Imports")
        b.click(".modal button[type=submit]")
        b.find_text(".page-head h1", "Imports", 15)
        home = b.js("return location.pathname")
        b.js(CHOOSE_FILE, "Export.zip", notion_export())
        b.click_el(b.find_text(".qa", "Import notes"))
        b.click(".notion-pick")
        b.find(".notion-item", 15)
        listed = b.js(items)
        check(len(listed) == 1 and "Journal" in listed[0] and "1 row" in listed[0], "what the export holds is listed first, its rows counted")
        check(b.js("return document.querySelector('.modal b').textContent") == "Notion/", "it goes into a folder of its own")
        b.shot("notion-import")
        b.click(".notion-import")
        b.find_text(".toast", "from Notion into Notion", 30)
        b.wait("return (document.querySelector('.note-title') || {}).value === 'Imported from Notion'", 15, "the report")
        check("Week 18" in editor_text(b), "then the report opens, naming the page linked to but not exported")
        b.click_el(b.find_text(".tree-item", "Notion", 15))
        b.find_text(".tree-item", "Journal", 15)
        check(b.js("return Array.from(document.querySelectorAll('.tree-row')).some(r => r.textContent.includes('📓') && r.textContent.includes('Journal'))"),
              "the database is a folder, with its icon")
        b.click_el(b.find_text(".tree-item", "Journal", 15))
        b.click_el(b.find_text(".tree-item", "2023-05-02", 15))
        b.wait("return (document.querySelector('.note-title') || {}).value === '2023-05-02'", 15, "the row")
        text = editor_text(b)
        check("Write tests" in text and "Buy milk" in text, "a row is a note named after its day, its tasks a checklist")
        check("Run them twice" in text, "a task's own text is in the day's note, under it")
        check("[[Week 18]]" in text, "with a link that waits for the page it names")

        # The same export again: what came already isn't imported again.
        b.js("history.pushState(null, '', arguments[0]); dispatchEvent(new PopStateEvent('popstate'));", home)
        b.click_el(b.find_text(".qa", "Import notes", 15))
        b.click(".notion-pick")
        b.find(".notion-item", 15)
        check("already here" in b.js(items)[0] and not b.js("return document.querySelector('.notion-item input').checked"),
              "importing it again, what came already is unticked")
        check(b.js("return document.querySelector('.notion-import').disabled"), "and there's nothing to import")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_move_to_vault(env):
    b = Browser()
    try:
        signup(b, uniq("mia"))
        new_note(b, "Trip photos", "Beach:" + KEYS["enter"])
        b.js("""
            const png = Uint8Array.from(atob('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg=='), c => c.charCodeAt(0));
            const dt = new DataTransfer();
            dt.items.add(new File([png], 'dot.png', {type: 'image/png'}));
            document.querySelector('.ed').dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));
        """)
        b.wait("return document.querySelector('.ed').textContent.includes('![[dot.png]]')", 15, "embed inserted")
        time.sleep(0.6)
        b.click(".vault-btn")
        b.click_el(b.find_text(".vault-menu button", "New vault"))
        b.type(".modal input", "Archive")
        b.click(".modal button[type=submit]")
        b.find_text(".page-head h1", "Archive", 15)
        b.click(".vault-btn")
        b.click_el(b.find_text(".vault-menu button", "My notes", 10))
        b.find_text(".page-head h1", "My notes", 15)
        # Any note, from its menu in the tree: not only quick notes.
        row = "Array.from(document.querySelectorAll('.tree-row')).find(r => r.textContent.trim() === arguments[0])"
        b.js(row + ".querySelector('.tree-more').click()", "Trip photos")
        b.click_el(b.find_text(".tree-menu button", "Move to vault", 5))
        b.find(".modal .mtv-name", 5)
        time.sleep(0.3)
        check(b.js("return document.querySelector('.mtv-name').value") == "Trip photos"
              and b.js("return Array.from(document.querySelectorAll('.mtv-vault option')).map(o => o.textContent)") == ["Archive"],
              "a vault's note is offered the other vaults, keeping its name")
        b.click(".mtv-folder")
        b.keys("2026")
        b.click(".modal button[type=submit]")
        b.wait("return !document.querySelector('.modal') && !Array.from(document.querySelectorAll('.tree-item .name')).some(e => e.textContent === 'Trip photos')",
               15, "the note leaves the vault")
        check(True, "a vault's note moves to another vault from the tree")
        b.click_el(b.find_text(".sb-link", "Trash"))
        b.find_text(".list-row", "Trip photos", 10)
        check(b.find_text(".list-row", "dot.png", 5) is not None, "the original and the picture only it used go to the trash")
        b.click(".vault-btn")
        b.click_el(b.find_text(".vault-menu button", "Archive", 10))
        b.click_el(b.find_text(".tree-item", "2026", 10))
        b.click_el(b.find_text(".tree-item", "Trip photos", 10))
        b.wait("return document.querySelector('.note-title') && document.querySelector('.note-title').value === 'Trip photos'", 10, "the moved note")
        check(b.js("return document.querySelector('.crumbs').textContent") == "Archive / 2026" and editor_text(b) == "Beach:\n![[dot.png]]",
              "it is in the folder picked, with its text")
        b.wait("return !!document.querySelector('.ed .w img[src^=\"blob:\"]')", 15, "image preview")
        # In attachments/ beside it there.
        b.click_el(b.find_text(".tree-item", "attachments", 10))
        b.find_text(".tree-item", "dot.png", 10)
        check("dot.png" in b.js("return Array.from(document.querySelectorAll('.tree-item .name')).map(e=>e.textContent).join(' ')"),
              "the picture it links to comes along and opens")
        # Attachments stay in their vault: only notes are offered the move.
        b.js(row + ".querySelector('.tree-more').click()", "dot.png")
        b.find(".tree-menu button", 5)
        check("Move to vault" not in b.js("return document.querySelector('.tree-menu').textContent"), "an attachment isn't offered to move to a vault")
        b.chord(KEYS["escape"])
        # A folder, with everything in it, from the note open in it.
        b.click(".vault-btn")
        b.click_el(b.find_text(".vault-menu button", "My notes", 10))
        b.find_text(".page-head h1", "My notes", 15)
        b.click(".sb-actions button[title='New folder']")
        b.type(".modal input", "Recipes")
        b.click(".modal button[type=submit]")
        b.wait("return !!" + row, 10, "the folder", "Recipes")
        b.js(row + ".querySelector('.tree-more').click()", "Recipes")
        b.click_el(b.find_text(".tree-menu button", "New note here", 5))
        b.find(".note-title", 10)
        time.sleep(0.4)
        b.keys("Soup" + KEYS["enter"])
        time.sleep(0.4)
        b.keys("leeks and potatoes")
        time.sleep(0.6)
        b.js(row + ".querySelector('.tree-more').click()", "Recipes")
        b.click_el(b.find_text(".tree-menu button", "Move to vault", 5))
        b.find(".modal .mtv-name", 5)
        time.sleep(0.3)
        check(b.js("return document.querySelector('.mtv-name').value") == "Recipes" and "Everything in it moves" in b.text(".modal"),
              "a folder is offered the move too, keeping its name")
        # The folders there: a list right under the field, as wide as it.
        menu = "document.querySelector('.suggest .menu')"
        b.click(".suggest-toggle")
        b.find(".suggest .menu", 5)
        placed = b.js("const f = document.querySelector('.mtv-folder').getBoundingClientRect(), m = " + menu + ".getBoundingClientRect();"
                      "return Math.abs(m.left - f.left) < 1 && Math.abs(m.right - f.right) < 1 && m.top >= f.bottom && m.top - f.bottom < 8;")
        check(placed and b.js("return Array.from(document.querySelectorAll('.suggest [role=option]')).map(o => o.textContent)") == ["2026", "2026/attachments"],
              "the other vault's folders open in a list under the folder field")
        b.keys(KEYS["down"] + KEYS["enter"])
        check(b.js("return document.querySelector('.mtv-folder').value") == "2026" and b.js("return !" + menu),
              "a folder is picked from the list with the keys")
        b.js("const i=document.querySelector('.mtv-folder'); i.focus(); i.select();")
        b.keys("zz")
        check(b.js("return !" + menu), "typing narrows the list (nothing matches: no list)")
        b.keys(KEYS["backspace"] + KEYS["backspace"])
        b.find(".suggest .menu", 5)
        b.chord(KEYS["escape"])
        check(b.js("return !" + menu + " && !!document.querySelector('.modal')"), "Escape closes the list, not the dialog")
        b.click(".modal button[type=submit]")
        b.wait("return !document.querySelector('.modal') && document.querySelector('.crumbs') && document.querySelector('.crumbs').textContent === 'Archive / Recipes'",
               20, "the moved folder's note")
        check(b.js("return document.querySelector('.note-title').value") == "Soup" and editor_text(b) == "leeks and potatoes",
              "a folder moves with its notes, and the note open in it is followed there")
        b.click(".vault-btn")
        b.click_el(b.find_text(".vault-menu button", "My notes", 10))
        b.find_text(".page-head h1", "My notes", 15)
        time.sleep(0.5)
        check(not b.js("return !!" + row, "Recipes"), "the folder leaves the vault")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()
