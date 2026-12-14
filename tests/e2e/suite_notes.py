"""Browser tests: notes, folders and vaults — quick notes, vault cards
and icons, the file tree (order, menu), duplicates, the trash. suite.py
runs them (TESTS)."""
import json, os, time

from common import uniq, check, severe_logs, new_note, share, png_file
from wd import Browser, KEYS, editor_text, signup


def test_quick_notes(env):
    b, m = Browser(), None
    cards = "return Array.from(document.querySelectorAll('.qn-card .nc-snip')).map(e => e.textContent)"
    try:
        signup(b, uniq("quinn"))
        # The shortcut, even from inside the editor: a new quick note, ready to type.
        b.js("const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();")
        b.chord(KEYS["alt"], "q")
        b.wait("return /^\\d{4}-\\d\\d-\\d\\d \\d\\d\\.\\d\\d$/.test((document.querySelector('.note-title') || {}).value || '')", 10, "a quick note opens")
        b.wait("return !!document.activeElement.closest('.ed')", 5, "the caret in its editor")
        check(True, "Alt+Q creates a quick note named by the time and puts the caret in its editor")
        check(b.js("return document.querySelector('.crumbs').textContent") == "Quick notes", "it is in the quick notes, not in a vault")
        b.keys("Call the dentist")
        time.sleep(0.8)
        check(editor_text(b) == "Call the dentist", "typing goes into the quick note")
        # Never in a vault: the sidebar keeps the vault's tree, without them.
        check(b.js("return document.querySelector('.vault-btn .vname').textContent") == "My notes"
              and not b.js("return Array.from(document.querySelectorAll('.tree-row')).some(r => r.textContent.includes('Quick notes'))"),
              "the sidebar keeps the vault and its tree, with no Quick notes folder")
        b.click(".vault-btn")
        check("Quick notes" not in b.js("return document.querySelector('.vault-menu, .menu').textContent"),
              "the vault switcher doesn't list them")
        b.click_el(b.find_text(".vault-menu button", "New vault"))
        b.type(".modal input", "quick notes")
        b.click(".modal button[type=submit]")
        b.find_text(".toast", "is the name of your quick notes", 10)
        check(b.js("return !!document.querySelector('.modal input')"), "no vault may be named like them")
        b.chord(KEYS["escape"])
        # Not shared, no comments; they leave by moving to a vault or being deleted.
        check(not b.js("return !!document.querySelector('.note-head button[aria-label=\"Share this note\"]')")
              and not b.js("return !!document.querySelector('.note-head button[aria-label=\"Comments\"]')"),
              "a quick note can't be shared and has no comments")
        check(b.js("return document.querySelectorAll('.sb-quick .sb-link').length") == 1,
              "the Quick notes entry in the sidebar doesn't list the notes")
        # The overview page: capture several thoughts without leaving it.
        b.click(".sb-quick .sb-link")
        b.find(".quick-capture textarea", 10)
        check(b.js("return location.pathname") == "/quick", "the Quick notes entry opens /quick")
        check(b.js("return !!document.querySelector('.sb-drawings .sb-link')"),
              "the sidebar keeps the vault's Drawings entry on the Quick notes page")
        check(b.js("return document.querySelector('.qn-head .qn-count').textContent") == "1 of 20", "the list's heading counts them against the limit")
        b.click(".quick-capture textarea")
        b.keys("Garden plan" + KEYS["enter"] + "tomatoes and beans")
        b.chord(KEYS["ctrl"], KEYS["enter"])
        b.wait("return document.querySelector('.quick-capture textarea').value === ''", 5, "the box is cleared")
        b.wait(cards + ".join('|') === 'Garden plan tomatoes and beans|Call the dentist'", 10, "two cards, newest first")
        check(b.js("return location.pathname") == "/quick", "Ctrl+Enter saves a quick note without leaving the page and clears the box")
        check(b.js("return Array.from(document.querySelectorAll('.qn-card .nc-title')).every(t => /^\\d{4}-\\d\\d-\\d\\d \\d\\d\\.\\d\\d/.test(t.textContent))"),
              "cards are a vault's note cards: the note's name, then the start of its text")
        b.keys("Old thought")
        b.click(".quick-capture button[type=submit]")
        b.wait(cards + ".join('|') === 'Old thought|Garden plan tomatoes and beans|Call the dentist'", 10, "three cards")
        b.wait("return document.activeElement === document.querySelector('.quick-capture textarea')", 5, "focus back in the box")
        check(True, "the Save button saves too and leaves the focus in the box")
        clash = b.js("""return Array.from(document.querySelectorAll('.qn-card')).filter(c => {
            const meta = c.querySelector('.nc-meta'), r = document.createRange();
            r.selectNodeContents(meta);
            const t = r.getBoundingClientRect(), a = c.querySelector('.qn-actions').getBoundingClientRect();
            const overlap = t.right > a.left && t.bottom > a.top && t.top < a.bottom;
            return overlap || meta.querySelector('span').getClientRects().length != 1;
        }).length""")
        b.shot("quick-notes-cards")
        check(clash == 0, "on narrow cards the time stays on one line, clear of the buttons")
        # A card opens its note.
        b.click_el(b.find_text(".qn-card .note-card", "Garden plan"))
        b.wait("return !!document.querySelector('.note-title') && document.querySelector('.note-title').value !== ''", 10, "the card opens its note")
        check(editor_text(b) == "Garden plan\ntomatoes and beans", "a card opens its note")
        b.js("history.back()")
        b.find(".quick-capture", 10)
        # Move to a vault: a name (default: the first line), the vault and a folder.
        b.js("Array.from(document.querySelectorAll('.qn-card')).find(c => c.textContent.includes('Garden plan')).querySelector('.qn-move').click()")
        b.find(".modal .mtv-name", 5)
        time.sleep(0.3)
        check(b.js("return document.querySelector('.mtv-name').value") == "Garden plan", "moving suggests the first line as the name")
        check(b.js("return Array.from(document.querySelectorAll('.mtv-vault option')).map(o => o.textContent)") == ["My notes"],
              "the vaults one can write to are offered")
        b.js("const i=document.querySelector('.mtv-name'); i.focus(); i.select();")
        b.keys("Vegetable garden")
        b.click(".mtv-folder")
        b.keys("Projects")
        b.click(".modal button[type=submit]")
        b.wait(cards + ".join('|') === 'Old thought|Call the dentist'", 15, "the moved note leaves the quick notes")
        # The card goes as soon as the original does; the dialog once it's
        # deleted for good, a request later (quick notes have no trash).
        b.wait("return !document.querySelector('.modal')", 10, "the dialog to close")
        check(True, "moving closes the dialog")
        check(b.js("return document.querySelector('.qn-count').textContent") == "2 of 20", "and makes room")
        b.click_el(b.find_text(".tree-item", "Projects", 10))
        b.click_el(b.find_text(".tree-item", "Vegetable garden", 10))
        b.wait("return document.querySelector('.note-title') && document.querySelector('.note-title').value === 'Vegetable garden'", 10, "the moved note")
        check(b.js("return Array.from(document.querySelectorAll('.tree-row.folder')).find(r => r.textContent.trim() === 'Projects').getAttribute('aria-expanded')") == "true"
              and b.js("return document.querySelector('.tree-row.active').textContent.trim()") == "Vegetable garden",
              "a folder stays open when a note in it is opened")
        check(b.js("return document.querySelector('.crumbs').textContent") == "My notes / Projects" and editor_text(b) == "Garden plan\ntomatoes and beans",
              "moving makes it a note of the vault, keeping its text")
        # Deleted for good: no trash.
        b.click(".sb-quick .sb-link")
        b.find(".qn-card", 10)
        b.js("Array.from(document.querySelectorAll('.qn-card')).find(c => c.textContent.includes('Call the dentist')).querySelector('.qn-delete').click()")
        b.answer()
        b.wait(cards + ".join('|') === 'Old thought'", 10, "deleted")
        check(True, "deleting a quick note takes it away for good")
        # Shortcut help and the settings toggle.
        b.chord(KEYS["ctrl"], "/")
        b.find(".modal table.keys", 5)
        check("Alt+Q" in b.js("return document.querySelector('.modal table.keys').textContent"), "the shortcut help lists Alt+Q")
        b.chord(KEYS["escape"])
        b.click(".user-btn")
        b.click_el(b.find_text(".menu.up button", "Settings"))
        b.click_el(b.find_text(".settings-nav button", "Editor"))
        b.click(".quick-sidebar-toggle")
        b.wait("return !document.querySelector('.sb-quick')", 5, "the section is gone")
        check(True, "the sidebar section can be turned off in Settings")
        b.click(".quick-sidebar-toggle")
        b.find(".sb-quick", 5)
        check(not severe_logs(b), "no browser errors")
        # Phone width: the overview page and the capture box fit and work.
        m = Browser(390, 844)
        signup(m, uniq("quip"))
        m.go(env.url + "quick")
        m.wait("const t = document.querySelector('.quick-capture textarea'); return t && !t.disabled", 20, "the capture box")
        # Loaded right after signing up: what that page hadn't sent yet is
        # sent without claiming anyone was offline.
        time.sleep(1)
        check(not m.js("return Array.from(document.querySelectorAll('.toast')).some(t => t.textContent.includes('offline'))"),
              "a page taking over changes an online page hadn't sent doesn't say \"offline\"")
        m.click(".quick-capture textarea")
        m.keys("Idea on the go")
        m.click(".quick-capture button[type=submit]")
        m.wait(cards + ".join('|') === 'Idea on the go'", 10, "the card on a phone")
        fits = m.js("""const w = innerWidth, r = e => e.getBoundingClientRect();
            const els = [document.querySelector('.quick-capture'), document.querySelector('.quick-capture .btn'),
                         document.querySelector('.qn-card'), document.querySelector('.qn-card .qn-move'),
                         document.querySelector('.qn-card .qn-delete')];
            return document.querySelector('.main').scrollWidth <= w && els.every(e => e && r(e).left >= 0 && r(e).right <= w);""")
        check(fits, "at 390px the capture box, its Save button and the cards fit the screen")
        m.shot("quick-mobile")
        check(not severe_logs(m), "no browser errors on the phone")
    finally:
        b.close()
        if m:
            m.close()


def test_vault_cards(env):
    b = Browser()
    try:
        signup(b, uniq("card"))
        b.click(".vault-btn")
        b.click_el(b.find_text(".vault-menu button", "All vaults", 10))
        card = b.find(".card-wrap", 10)
        b.click_el(b.find(".card-wrap .card-cog", 5))
        b.find_text(".modal", "Vault settings", 5)
        check(b.js("return document.querySelector('.modal input')?.value") == "My notes", "the cog opens that vault's settings")
        b.chord(KEYS["escape"])
        b.wait("return !document.querySelector('.modal')", 5, "the dialog closes")
        b.click_el(b.find(".card-wrap .card", 5))
        b.wait("return location.pathname.startsWith('/v/')", 10, "the vault opens")
        check(True, "the rest of the card still opens the vault")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_vault_icons(env):
    a, b = Browser(), Browser()
    btn_icon = "(document.querySelector('.vault-btn .vault-emoji') || {}).textContent"
    shared_card = "Array.from(document.querySelectorAll('.card')).find(c => c.textContent.includes('Shared with you'))"
    try:
        an, bn = uniq("ivy"), uniq("ike")
        signup(a, an)
        signup(b, bn)
        share(a, ".sb-bottom button:nth-child(2)", bn, by=b)
        b.click(".vault-btn")
        b.click_el(b.find_text(".vault-menu button", "All vaults", 10))
        b.wait("return !!" + shared_card, 15, "the shared vault's card")
        a.click(".sb-label button[title='Vault settings']")
        a.find(".icon-pick", 5)
        a.js("document.querySelector('.emoji-btn[aria-label=\"🌱\"]').click()")
        a.wait("return " + btn_icon + " === '🌱'", 10, "the emoji in the switcher")
        check(True, "an emoji from the list becomes the vault's icon")
        b.wait("const c = " + shared_card + "; return (c.querySelector('.vault-emoji') || {}).textContent === '🌱'", 15, "the member's card")
        check(True, "members see it right away")
        # WebDriver can't type characters outside the BMP: set the box's value,
        # as pasting it does.
        a.js("const i = document.querySelector('.emoji-search'); i.value = '🦊'; i.dispatchEvent(new Event('input'))")
        a.click(".emoji-use")
        a.wait("return " + btn_icon + " === '🦊'", 10, "the pasted emoji")
        check(True, "any emoji can be pasted or typed into the search box instead")
        # A picture: made a small square from the image, shown instead of the emoji.
        text = os.path.join(env.data, "not-an-image.png")
        with open(text, "w") as f:
            f.write("hello")
        a.type(".picture-input", text)
        a.find_text(".toast.error", "isn't an image", 10)
        check(a.js("return " + btn_icon) == "🦊", "a file that isn't an image is refused with a message")
        pic = os.path.join(env.data, "wide.png")
        png_file(pic, 300, 200)
        a.type(".picture-input", pic)
        a.wait("const i = document.querySelector('.vault-btn img.vault-pic'); return !!i && i.complete && i.naturalWidth > 0", 15, "the picture")
        w, h, src = a.js("const i = document.querySelector('.vault-btn img.vault-pic'); return [i.naturalWidth, i.naturalHeight, i.src.slice(0, 11)]")
        check(w == h == 128 and src == "data:image/", f"an uploaded image becomes a 128 px square picture ({w}×{h})")
        b.wait("const c = " + shared_card + "; return !!c.querySelector('img.vault-pic')", 15, "the member's card")
        check(True, "members see the picture too")
        stored = b"".join(open(os.path.join(env.data, f), "rb").read() for f in os.listdir(env.data) if f.startswith("notekpr.db"))
        check("🦊".encode() not in stored and "🌱".encode() not in stored and b'"picture"' not in stored,
              "the server only ever stores icon and picture encrypted")
        a.click(".icon-remove")
        a.wait("return !document.querySelector('.vault-btn .vault-pic, .vault-btn .vault-emoji')", 10, "the generic icon")
        check(True, "Remove goes back to the generic icon")
        check(not severe_logs(a, b), "no browser errors")
    finally:
        a.close()
        b.close()


def test_entry_icons(env):
    a, b = Browser(), Browser()
    row = "Array.from(document.querySelectorAll('.tree-row')).filter(r => r.textContent.trim().endsWith(arguments[0]))"
    def row_icon(br, name):
        return br.js("const r = " + row + "[0]; return r ? (r.querySelector('.entry-icon') || {}).textContent || null : 'missing'", name)
    def row_pic(br, name):
        return br.js("const i = " + row + "[0].querySelector('img.entry-pic'); return !!i && i.complete && i.naturalWidth > 0", name)
    def set_icon(br, name, emoji):
        br.js(row + "[0].querySelector('.tree-more').click()", name)
        br.click_el(br.find_text(".tree-menu button", "Set icon", 5))
        br.find(".modal .icon-pick", 5)
        br.js("document.querySelector('.modal .emoji-btn[aria-label=\"' + arguments[0] + '\"]').click()", emoji)
        br.wait("return !document.querySelector('.modal')", 5, "the dialog closes")
    try:
        an, bn = uniq("ora"), uniq("oto")
        signup(a, an)
        signup(b, bn)
        share(a, ".sb-bottom button:nth-child(2)", bn, by=b)
        new_note(a, "Trip", "Packing list")
        url = a.js("return location.pathname")
        # Before the title, a button to add one; the title stays where it is.
        title_x = "return document.querySelector('.note-title').getBoundingClientRect().left"
        x = a.js(title_x)
        a.click(".note-title-row .note-icon.add")
        a.find(".modal .icon-pick", 5)
        a.js("document.querySelector('.modal .emoji-btn[aria-label=\"🌱\"]').click()")
        a.wait("return !document.querySelector('.modal')", 5, "the dialog closes")
        check(a.js("return document.querySelector('.note-title-row .note-icon').textContent") == "🌱" and a.js(title_x) == x,
              "the button before the title adds an icon, without moving the title")
        check(row_icon(a, "Trip") == "🌱", "a note's icon shows in the tree too")
        a.wait("return Array.from(document.querySelectorAll('.sb-link')).some(e => e.textContent.includes('Trip') && (e.querySelector('.entry-icon') || {}).textContent === '🌱')", 5, "Recent")
        check(True, "and in Recent")
        b.go(env.url.rstrip("/") + url)
        b.wait("return " + row + ".length === 1", 20, "the tree", "Trip")
        b.wait("const r = " + row + "[0]; return (r.querySelector('.entry-icon') || {}).textContent === '🌱'", 15, "the member's tree", "Trip")
        check(True, "members see it")
        # Folders: one with an entry, and one only there because notes are in it.
        a.click(".sb-actions button[title='New folder']")
        a.type(".modal input", "Travel")
        a.click(".modal button[type=submit]")
        a.wait("return " + row + ".length === 1", 10, "the folder", "Travel")
        a.js(row + "[0].querySelector('.tree-more').click()", "Travel")
        a.click_el(a.find_text(".tree-menu button", "Set icon", 5))
        a.find(".modal .icon-pick", 5)
        # WebDriver can't type characters outside the BMP: set the box's
        # value, as pasting it does.
        a.js("const i = document.querySelector('.modal .emoji-search'); i.value = '🧳'; i.dispatchEvent(new Event('input'))")
        a.click(".modal .emoji-use")
        a.wait("return !document.querySelector('.modal')", 5, "the dialog closes")
        check(row_icon(a, "Travel") == "🧳", "a folder gets an icon, any emoji can be pasted")
        # A note made by following a link to one that doesn't exist yet: its
        # folder is only there because the note is in it.
        new_note(a, "Links", "[[Ideas/Spark]]")
        a.chord(KEYS["ctrl"], "e")
        a.click("article.reading a.wl[data-create]")
        a.wait("return document.querySelector('.note-title') && document.querySelector('.note-title').value === 'Spark'", 10, "the new note")
        a.chord(KEYS["ctrl"], "e")
        a.wait("return " + row + ".length === 1", 10, "the Ideas folder", "Ideas")
        set_icon(a, "Ideas", "💡")
        check(row_icon(a, "Ideas") == "💡" and a.js("return " + row + ".length", "Ideas") == 1,
              "so does a folder that only held notes, without showing twice")
        # Every emoji, by group, the recent ones first; found by name or
        # keyword, Enter takes the first found.
        a.js(row + "[0].querySelector('.tree-more').click()", "Ideas")
        a.click_el(a.find_text(".tree-menu button", "Set icon", 5))
        a.find(".modal .emoji-search", 5)
        a.wait("return document.activeElement === document.querySelector('.modal .emoji-search')", 5, "the focus")
        n = a.js("return document.querySelectorAll('.modal .emoji-scroll .emoji-btn').length")
        check(n > 1800, f"every emoji is offered, by group ({n})")
        recent = a.js("return Array.from(document.querySelectorAll('.modal .emoji-recent .emoji-btn')).map(b => b.dataset.e)")
        check(recent == ["💡", "🧳", "🌱"], f"the recent ones first, the search box focused ({recent})")
        a.shot("icon-picker")
        a.click(".modal .emoji-group-btn[title='Flags']")
        check(a.js("return document.querySelector('.modal .emoji-scroll').scrollTop") > 1000, "a group's button jumps to it")
        a.click(".modal .emoji-search")
        a.keys("tada")
        a.wait("return (document.querySelector('.modal .emoji-scroll .emoji-btn') || {}).dataset?.e === '🎉'", 5, "found")
        check(not a.js("return !!document.querySelector('.modal .emoji-recent')"), "found by a keyword")
        a.keys(KEYS["backspace"] * 4 + "seedl")
        a.wait("return (document.querySelector('.modal .emoji-scroll .emoji-btn') || {}).dataset?.e === '🌱'", 5, "found")
        a.keys(KEYS["enter"])
        a.wait("return !document.querySelector('.modal')", 5, "the dialog closes")
        check(row_icon(a, "Ideas") == "🌱", "found by the start of its name; Enter takes it")
        # A picture: an uploaded image becomes a small square picture, shown
        # where the emoji was — by the title, in the tree, for members too.
        a.go(env.url.rstrip("/") + url)
        a.find(".note-title-row .note-icon", 15)
        a.click(".note-title-row .note-icon")
        a.find(".modal .icon-pick", 5)
        check(not a.js("return !!document.querySelector('.modal .pic-btn')"), "no recent pictures to offer yet")
        pic = os.path.join(env.data, "trip.png")
        png_file(pic, 300, 200)
        a.type(".modal .picture-input", pic)
        a.wait("return !document.querySelector('.modal')", 10, "the dialog closes")
        by_title = "document.querySelector('.note-title-row .note-icon img.entry-pic')"
        a.wait("const i = " + by_title + "; return !!i && i.complete && i.naturalWidth > 0", 10, "the picture by the title")
        w, h = a.js("const i = " + by_title + "; return [i.naturalWidth, i.naturalHeight]")
        check(w == h == 64, f"an uploaded image becomes a 64 px square picture as the note's icon ({w}×{h})")
        check(row_pic(a, "Trip") and row_icon(a, "Trip") is None, "it shows in the tree instead of the emoji")
        b.wait("const r = " + row + "[0]; return !!r.querySelector('img.entry-pic')", 15, "the member's tree", "Trip")
        check(True, "members see the picture too")
        # The folder: the picture given lately is offered again.
        a.js(row + "[0].querySelector('.tree-more').click()", "Travel")
        a.click_el(a.find_text(".tree-menu button", "Set icon", 5))
        a.find(".modal .pic-btn", 5)
        a.click(".modal .pic-btn")
        a.wait("return !document.querySelector('.modal')", 5, "the dialog closes")
        a.wait("return !!" + row + "[0].querySelector('img.entry-pic')", 5, "the folder's picture", "Travel")
        check(row_icon(a, "Travel") is None, "a recent picture is offered again, for a folder too")
        # Clicking the icon by the title changes it; Remove takes it away.
        a.go(env.url.rstrip("/") + url)
        a.find(".note-title-row .note-icon", 15)
        a.click(".note-title-row .note-icon")
        a.find(".modal .icon-pick", 5)
        a.click(".modal .icon-remove")
        a.wait("return !document.querySelector('.modal') && !document.querySelector('.note-title-row .note-icon:not(.add)')", 5, "removed")
        check(row_icon(a, "Trip") is None and not row_pic(a, "Trip") and a.js("return !!document.querySelector('.note-title-row .note-icon.add')"),
              "the icon by the title opens the choice; Remove takes it away and the button to add one is back")
        b.wait("const r = " + row + "[0]; return !r.querySelector('.entry-icon')", 15, "removed for the member", "Trip")
        # SVG files: drawn at the picture's full size, whatever size they
        # give themselves (24 pixels, or only a viewBox, which browsers
        # draw small) — the circle fills its picture as it fills the file.
        for name, attrs in [("sized.svg", 'width="24" height="24" viewBox="0 0 24 24"'), ("loose.svg", 'viewBox="0 0 24 24"')]:
            svg = os.path.join(env.data, name)
            with open(svg, "w") as f:
                f.write(f'<svg xmlns="http://www.w3.org/2000/svg" {attrs}><circle cx="12" cy="12" r="11" fill="red"/></svg>')
            a.click(".note-title-row .note-icon")
            a.find(".modal .icon-pick", 5)
            a.type(".modal .picture-input", svg)
            a.wait("return !document.querySelector('.modal')", 10, "the dialog closes")
            a.wait("const i = " + by_title + "; return !!i && i.complete && i.naturalWidth > 0", 10, "the picture by the title")
            w, filled = a.js("const i = " + by_title + "; const c = document.createElement('canvas'); c.width = c.height = i.naturalWidth;"
                             "const x = c.getContext('2d'); x.drawImage(i, 0, 0); const d = x.getImageData(0, 0, c.width, c.height).data;"
                             "let n = 0; for (let k = 3; k < d.length; k += 4) if (d[k] > 128) n++; return [i.naturalWidth, n / (c.width * c.height)]")
            check(w == 64 and filled > 0.6, f"an SVG ({name}) becomes a 64 px picture its drawing fills ({w} px, {filled:.2f} filled)")
        check(not severe_logs(a, b), "no browser errors")
    finally:
        a.close()
        b.close()


# WebDriver can't drive HTML5 drag and drop: fire the events a real drag
# fires, from the tree's entry named `src` to `frac` of the way down the
# one named `dst`.
def tree_drag_over(br, src, dst, frac):
    br.js("""const find = n => Array.from(document.querySelectorAll('.tree-row')).find(r => r.textContent.trim() === n);
        const src = find(arguments[0]), dst = find(arguments[1]), r = dst.getBoundingClientRect();
        window.__drag = {src, dst, dt: new DataTransfer()};
        window.__drag.at = {bubbles: true, cancelable: true, dataTransfer: window.__drag.dt, clientX: r.left + r.width / 2, clientY: r.top + r.height * arguments[2]};
        src.dispatchEvent(new DragEvent('dragstart', {bubbles: true, dataTransfer: window.__drag.dt}));
        dst.querySelector('.tree-item').dispatchEvent(new DragEvent('dragover', window.__drag.at));""", src, dst, frac)


def tree_drop(br):
    br.js("""const d = window.__drag;
        d.dst.querySelector('.tree-item').dispatchEvent(new DragEvent('drop', d.at));
        d.src.dispatchEvent(new DragEvent('dragend', {bubbles: true, dataTransfer: d.dt}));""")


def test_tree_order(env):
    a, b = Browser(), Browser()
    names = "Array.from(document.querySelectorAll('.tree-row')).map(r => r.textContent.trim()).filter(n => ['Garden', 'Kitchen', 'Alpha', 'Bravo', 'Charlie'].includes(n))"
    row = "Array.from(document.querySelectorAll('.tree-row')).find(r => r.textContent.trim() === arguments[0])"
    def wait_order(br, want, what):
        try:
            br.wait("return JSON.stringify(" + names + ") === arguments[0]", 15, what, json.dumps(want, separators=(",", ":")))
        except RuntimeError:
            raise RuntimeError(f"{what}: {br.js('return ' + names)}, not {want}")
        check(True, what)
    drag_over, drop = tree_drag_over, tree_drop
    def drag(br, src, dst, frac, mark):
        drag_over(br, src, dst, frac)
        br.wait("return " + row + ".classList.contains(arguments[1])", 5, "the drop mark", dst, mark)
        drop(br)
    try:
        an, bn = uniq("nadia"), uniq("nils")
        signup(a, an)
        signup(b, bn)
        share(a, ".sb-bottom button:nth-child(2)", bn, by=b)
        for t in ["Bravo", "Alpha", "Charlie"]:
            new_note(a, t, t.lower())
        url = a.js("return location.pathname")
        for f in ["Kitchen", "Garden"]:
            a.click(".sb-actions button[title='New folder']")
            a.type(".modal input", f)
            a.click(".modal button[type=submit]")
            a.wait("return !!" + row, 10, "the folder", f)
        wait_order(a, ["Garden", "Kitchen", "Alpha", "Bravo", "Charlie"], "folders first, then notes, each A–Z")
        check(not a.js("return !!document.querySelector('.sb-sort')"), "nothing to sort back yet")

        # Between two notes: a line shows where it goes.
        drag_over(a, "Charlie", "Alpha", 0.2)
        a.wait("return " + row + ".classList.contains('drop-before')", 5, "the line", "Alpha")
        check(a.js("return getComputedStyle(" + row + ", '::before').height", "Alpha") == "2px", "a line above the row shows where it will go")
        drop(a)
        wait_order(a, ["Garden", "Kitchen", "Charlie", "Alpha", "Bravo"], "dropped above Alpha, it stays there")
        drag(a, "Alpha", "Bravo", 0.8, "drop-after")
        wait_order(a, ["Garden", "Kitchen", "Charlie", "Bravo", "Alpha"], "and below Bravo")
        drag(a, "Kitchen", "Garden", 0.1, "drop-before")
        wait_order(a, ["Kitchen", "Garden", "Charlie", "Bravo", "Alpha"], "folders are put in order among folders")
        # Folders stay above notes: over a note, a folder goes into the note's folder.
        drag_over(a, "Garden", "Charlie", 0.5)
        a.wait("return document.querySelector('.tree').classList.contains('drop') && !document.querySelector('.drop-before, .drop-after')", 5, "the top level marked")
        drop(a)
        check(a.js("return JSON.stringify(" + names + ")") == json.dumps(["Kitchen", "Garden", "Charlie", "Bravo", "Alpha"], separators=(",", ":")),
              "a folder can't go between notes")

        # Members see the same order.
        b.go(env.url.rstrip("/") + url)
        wait_order(b, ["Kitchen", "Garden", "Charlie", "Bravo", "Alpha"], "members see the same order")

        # Onto a folder: into it.
        drag(a, "Bravo", "Garden", 0.5, "drop")
        a.wait("return " + row + ".getAttribute('aria-level') === '2'", 10, "Bravo inside Garden", "Bravo")
        check(True, "dropped on a folder, a note goes into it")

        # Back to A–Z.
        a.click(".sb-sort")
        wait_order(a, ["Garden", "Bravo", "Kitchen", "Alpha", "Charlie"], "Sort A–Z puts the top level back in order")
        wait_order(b, ["Garden", "Kitchen", "Alpha", "Charlie"], "for members too")
        check(not severe_logs(a, b), "no browser errors")
    finally:
        a.close()
        b.close()


def test_tree_menu(env):
    b = Browser(1300, 900)
    row = "Array.from(document.querySelectorAll('.tree-row')).find(r => r.textContent.trim() === arguments[0])"
    menu_box = """const m = document.querySelector('.tree-menu'); if (!m) return null; const r = m.getBoundingClientRect();
        const last = [...m.querySelectorAll('button')].pop(), l = last.getBoundingClientRect();
        const hit = document.elementFromPoint(l.left + l.width / 2, l.top + l.height / 2);
        return {top: r.top, bottom: r.bottom, left: r.left, right: r.right, w: innerWidth, h: innerHeight,
                last: last.textContent.trim(), shows: !!hit && last.contains(hit), inSidebar: !!m.closest('.sidebar')};"""
    def whole(box):
        return box and box["top"] >= 0 and box["left"] >= 0 and box["bottom"] <= box["h"] and box["right"] <= box["w"] and box["shows"]
    def closed():
        return b.js("return !document.querySelector('.tree-menu')")
    try:
        signup(b, uniq("tilda"))
        b.wait("return !!" + row, 10, "the welcome note in the tree", "Welcome")

        # Right-click below the notes: the vault's top level.
        b.wait("const t = document.querySelector('.sb-notes .tree').getBoundingClientRect(), s = document.querySelector('.sb-scroll').getBoundingClientRect();"
               "return s.bottom - t.bottom < 20", 5, "the tree reaches the sidebar's bottom")
        # Below the rows, and above the sidebar's bottom edge.
        x, y = b.js("const t = document.querySelector('.sb-notes .tree').getBoundingClientRect(), s = document.querySelector('.sb-scroll').getBoundingClientRect();"
                    "return [Math.round(t.left + t.width / 2), Math.round(Math.min(t.bottom, s.bottom - 10) - 6)]")
        check(b.js("const e = document.elementFromPoint(arguments[0], arguments[1]); return !!e.closest('.tree') && !e.closest('.tree-row')", x, y),
              "there is empty space in the tree")
        b.context_click(None, x, y)
        b.find(".tree-menu", 5)
        items = b.js("return [...document.querySelectorAll('.tree-menu button')].map(x => x.textContent.trim())")
        check(items == ["New note", "New drawing", "New folder"], f"a right-click on empty space offers the top level's new things ({items})")
        b.click_el(b.find_text(".tree-menu button", "New folder", 5))
        b.type(".modal input", "Archive")
        b.click(".modal button[type=submit]")
        b.wait("return " + row + "?.getAttribute('aria-level') === '1'", 10, "the folder at the top level", "Archive")
        check(True, "and makes the folder at the top level")

        # Enough notes for the sidebar to scroll, in a short window.
        b.resize(1300, 560)
        time.sleep(0.3)
        for i in range(1, 9):
            if b.js("const s = document.querySelector('.sb-scroll'); return s.scrollHeight > s.clientHeight + 80"):
                break
            new_note(b, f"Note {i}", "text")
        check(b.js("const s = document.querySelector('.sb-scroll'); return s.scrollHeight > s.clientHeight"), "the sidebar scrolls")
        b.js("document.querySelector('.sb-scroll').scrollTop = 1e6")
        time.sleep(0.3)
        scrolled = b.js("return document.querySelector('.sb-scroll').scrollTop")

        # Right-click the last entry: its whole menu, at the pointer, outside the sidebar.
        last = b.js("return [...document.querySelectorAll('.tree-row')].pop().textContent.trim()")
        item = b.js("return " + row + ".querySelector('.tree-item')", last)
        b.context_click(item)
        b.find(".tree-menu", 5)
        box = b.js(menu_box)
        check(whole(box) and box["last"] == "Move to trash", f"the last entry's menu shows whole, down to Move to trash ({box})")
        check(not box["inSidebar"], "drawn outside the sidebar")
        check(b.js("return document.querySelector('.sb-scroll').scrollTop") == scrolled, "the sidebar didn't scroll")
        check(b.js("return " + row + ".classList.contains('menu-open')", last), "the entry shows whose menu it is")
        pointer = b.js("const r = arguments[0].getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]", item)
        # Upward from the pointer, or moved up as far as it must.
        check(abs(box["left"] - pointer[0]) < 2 and box["top"] < pointer[1] <= box["bottom"] + 1,
              f"near the window's bottom it opens at the pointer, upward ({box}, {pointer})")
        b.chord(KEYS["escape"])
        b.wait("return !document.querySelector('.tree-menu')", 5, "the menu closes")
        check(True, "Escape closes it")

        # Scrolling the sidebar closes it: its entry moves away.
        b.context_click(item)
        b.find(".tree-menu", 5)
        b.js("document.querySelector('.sb-scroll').scrollTop -= 40")
        b.wait("return !document.querySelector('.tree-menu')", 5, "the menu closes")
        check(True, "scrolling the sidebar closes it")
        b.context_click(item)
        b.find(".tree-menu", 5)
        # (Taller again: room for the menus below.)
        b.resize(1300, 900)
        b.wait("return !document.querySelector('.tree-menu')", 5, "the menu closes")
        check(True, "so does the window changing size")

        # A note's menu from its "…" button, by keyboard: its first item takes the focus.
        b.js(row + ".querySelector('.tree-more').focus()", "Welcome")
        time.sleep(0.3)  # the sidebar's scroll to it, which would close the menu
        b.chord(KEYS["enter"])
        b.find(".tree-menu", 5)
        more = b.js("const r = " + row + ".querySelector('.tree-more').getBoundingClientRect(); return [r.right, r.bottom]", "Welcome")
        box = b.js(menu_box)
        check(whole(box) and abs(box["right"] - more[0]) < 2 and (abs(box["top"] - more[1]) < 4 or box["bottom"] < more[1]),
              f"the … button's menu opens at the button, whole ({box}, {more})")
        check(b.js("return document.activeElement === document.querySelector('.tree-menu button')"), "its first item has the focus")
        b.chord(KEYS["down"])
        check(b.js("return document.activeElement === document.querySelectorAll('.tree-menu button')[1]"), "the arrow keys go through the items")
        b.chord(KEYS["escape"])
        b.wait("return !document.querySelector('.tree-menu')", 5, "the menu closes")
        check(b.js("return document.activeElement === " + row + ".querySelector('.tree-more')", "Welcome"), "Escape gives the focus back")

        # Shift+F10 (or the Menu key) on an entry.
        b.js(row + ".querySelector('.tree-item').focus()", "Archive")
        time.sleep(0.3)
        b.chord(KEYS["shift"], KEYS["f10"])
        b.find(".tree-menu", 5)
        check(b.js("return document.querySelector('.tree-menu').textContent.includes('New note here')"), "Shift+F10 opens the focused entry's menu")
        b.click_el(b.find_text(".tree-menu button", "New note here", 5))
        b.wait("return !document.querySelector('.tree-menu') && " + row + ".getAttribute('aria-expanded') === 'true'", 10, "the new note", "Archive")
        check(True, "and its items work")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_duplicate(env):
    b = Browser()
    row = "Array.from(document.querySelectorAll('.tree-row')).find(r => r.querySelector('.name')?.textContent === arguments[0])"
    names = "Array.from(document.querySelectorAll('.tree-row .name')).map(n => n.textContent).filter(n => /^(Alpha|Bravo|Aardvark)/.test(n))"
    def duplicate(name):
        b.context_click(b.js("return " + row + ".querySelector('.tree-item')", name))
        b.click_el(b.find_text(".tree-menu button", "Duplicate", 5))
    def wait_text(text, what):
        end = time.time() + 10
        while editor_text(b) != text:
            if time.time() > end:
                raise RuntimeError(f"{what}: {editor_text(b)!r}, not {text!r}")
            time.sleep(0.2)
    def opened(name, text):
        b.wait("return !!" + row, 10, "the copy in the tree", name)
        b.wait("return document.querySelector('.note-title')?.value === arguments[0]", 10, "the copy opened", name)
        wait_text(text, "the copy's text")
        return b.js("return location.pathname")
    try:
        signup(b, uniq("dora"))
        new_note(b, "Plan", "Pack the tent")
        first = b.js("return location.pathname")
        b.click(".note-title-row .note-icon.add")
        b.find(".modal .icon-pick", 5)
        b.js("document.querySelector('.modal .emoji-btn[aria-label=\"🌱\"]').click()")
        b.wait("return !document.querySelector('.modal')", 5, "the dialog closes")

        # From the tree's menu: a copy beside it, with its text and icon, opened.
        duplicate("Plan")
        copy = opened("Plan 2", "Pack the tent")
        check(copy != first, "Duplicate in the tree's menu makes a copy, named after it, and opens it")
        check(b.js("return " + row + ".querySelector('.entry-icon')?.textContent", "Plan 2") == "🌱", "with its icon")
        check(b.js("return !!" + row, "Plan"), "the original stays")
        # Each a note of its own.
        b.click(".ed .ln")
        b.keys(KEYS["end"] + " and the stove")
        time.sleep(0.6)
        b.js(row + ".querySelector('.tree-item').click()", "Plan")
        b.wait("return location.pathname === arguments[0]", 10, "the original open", first)
        wait_text("Pack the tent", "the original's text")
        check(True, "changing the copy leaves the original as it was")

        # From the note's own menu.
        b.click("button.icon-btn[title='More']")
        b.click_el(b.find_text(".menu button", "Duplicate", 5))
        third = opened("Plan 3", "Pack the tent")
        check(third not in (first, copy), "and from the note's More menu")

        # Folders have no Duplicate.
        b.click(".sb-actions button[title='New folder']")
        b.type(".modal input", "Trips")
        b.click(".modal button[type=submit]")
        b.wait("return !!" + row, 10, "the folder", "Trips")
        b.context_click(b.js("return " + row + ".querySelector('.tree-item')", "Trips"))
        b.find(".tree-menu", 5)
        check(not b.js("return [...document.querySelectorAll('.tree-menu button')].some(x => x.textContent.includes('Duplicate'))"),
              "a folder's menu has no Duplicate")

        # Put in order by hand, the copy comes right after it, and stays there.
        def note_in(folder, title):
            b.context_click(b.js("return " + row + ".querySelector('.tree-item')", folder))
            b.click_el(b.find_text(".tree-menu button", "New note here", 5))
            b.wait("return document.querySelector('.note-title')?.value === 'Untitled' && document.activeElement?.classList.contains('note-title')", 10, "the new note")
            b.keys(title + KEYS["enter"])
            b.wait("return !!" + row, 10, "the note in the tree", title)
        b.chord(KEYS["escape"])
        for t in ["Bravo", "Alpha"]:
            note_in("Trips", t)
        def order(want, what):
            b.wait("return JSON.stringify(" + names + ") === arguments[0]", 10, what, json.dumps(want, separators=(",", ":")))
        order(["Alpha", "Bravo"], "A–Z at first")
        tree_drag_over(b, "Alpha", "Bravo", 0.8)
        b.wait("return " + row + ".classList.contains('drop-after')", 5, "the drop mark", "Bravo")
        tree_drop(b)
        order(["Bravo", "Alpha"], "Alpha below Bravo")
        duplicate("Bravo")
        opened("Bravo 2", "")
        order(["Bravo", "Bravo 2", "Alpha"], "the copy after Bravo")
        check(True, "among entries put in order by hand, the copy comes right after its original")
        # Alpha, last, gets its copy right after it anyway: it stays there
        # once another note comes.
        duplicate("Alpha")
        opened("Alpha 2", "")
        note_in("Trips", "Aardvark")
        order(["Bravo", "Bravo 2", "Alpha", "Alpha 2", "Aardvark"], "the copy still after Alpha")
        check(True, "and stays there when other notes come")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_undo_purge(env):
    """Deleting for good can be undone from the trash for a while."""
    a, b = Browser(), Browser()
    try:
        an, bn = uniq("uma"), uniq("vic")
        signup(a, an)
        signup(b, bn)
        new_note(a, "Keeper", "worth keeping")
        path = a.js("return location.pathname")
        share(a, ".sb-bottom button:nth-child(2)", bn, by=b)
        b.go(env.url.rstrip("/") + path)
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('worth keeping')", 20, "vic sees the note")
        a.click(".note-head .tb-drop .icon-btn")
        a.click_el(a.find_text(".menu button", "Move to trash"))
        time.sleep(0.6)
        a.click_el(a.find_text(".sb-link", "Trash"))
        a.click_el(a.find_text(".list-row .btn", "Delete forever"))
        asked = a.answer()
        a.find_text(".trash-gone-list .list-row", "Keeper", 10)
        check("undo it here for 30 days" in asked, "deleting for good says it can be undone, and for how long")
        check("The trash is empty." in a.text(".page-body") and "kept until" in a.text(".trash-gone-list"),
              "gone from the trash, listed as deleted for good")
        check(not a.js("return Array.from(document.querySelectorAll('.sb-link')).some(e => e.textContent.includes('Keeper'))"),
              "and nowhere else (not in Recent)")
        b.wait("return !document.querySelector('.ed')", 15, "gone for vic too")
        a.shot("trash-deleted-for-good")
        a.click_el(a.find_text(".trash-gone-list .btn", "Undo"))
        a.find_text(".toast", "Back in the trash", 10)
        a.wait("return !document.querySelector('.trash-gone-list')", 10, "nothing left to undo")
        a.click_el(a.find_text(".list-row .btn", "Restore", 10))
        a.click_el(a.find_text(".tree-item", "Keeper", 10))
        a.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('worth keeping')", 20,
               "restored with its text")
        b.go(env.url.rstrip("/") + path)
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('worth keeping')", 20,
               "and vic has it back too")
        check(not severe_logs(a, b), "no browser errors")
    finally:
        a.close()
        b.close()
