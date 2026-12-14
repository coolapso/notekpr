"""Browser tests: the app around the notes — the main features together,
the interface's basics, phones and the home screen, the graph, a note's
width. suite.py runs them (TESTS)."""
import time

from common import uniq, check, severe_logs, new_note, share, cdp
from wd import Browser, KEYS, editor_text, signup


def test_features(env):
    a, v = Browser(), Browser()
    try:
        an, vn = uniq("eve"), uniq("vic")
        signup(a, an)
        signup(v, vn)
        new_note(a, "Ideas", "Plant a #garden" + KEYS["enter"] + "See [[Plans]]")
        new_note(a, "Plans", "Weekend plans")
        time.sleep(0.6)
        check(a.js("return Array.from(document.querySelectorAll('.panel section h3')).find(h => h.textContent.includes('Backlinks')).querySelector('.count').textContent") == "1", "backlink is detected")
        a.js("const t=document.querySelector('.note-title'); t.focus(); t.select();")
        a.keys("Roadmap" + KEYS["enter"])
        time.sleep(1)
        a.click_el(a.find_text(".tree-item", "Ideas"))
        time.sleep(1)
        check(editor_text(a) == "Plant a #garden\nSee [[Roadmap]]", "renaming a note updates links to it")
        a.click(".seg button[title^='Reading']")
        time.sleep(0.6)
        check(a.js("return !!document.querySelector('.reading a.wl[data-note]') && !!document.querySelector('.reading a.tg')"), "reading view renders wiki links and tags")
        a.click(".seg button[title='Live preview']")
        a.chord(KEYS["ctrl"], "k")
        a.find(".palette input", 5)
        a.keys("road")
        time.sleep(0.4)
        check(a.js("return Array.from(document.querySelectorAll('.palette-item .grow')).map(e=>e.textContent)") == ["Roadmap"], "quick switcher finds notes")
        a.chord(KEYS["escape"])
        a.chord(KEYS["ctrl"], KEYS["shift"], "F")
        a.find(".search-bar input", 5)
        a.keys("tag:garden")
        time.sleep(0.6)
        check(a.js("return document.querySelectorAll('.result').length") == 1, "full-text search filters by tag")
        a.chord(KEYS["escape"])
        share(a, ".sb-bottom button:nth-child(2)", vn, role="viewer", by=v)
        time.sleep(2)
        v.click(".vault-btn")
        v.find(".vault-menu .badge[title*='read only']", 15)
        v.js("document.querySelector('.vault-menu .badge[title*=\"read only\"]').closest('button').click()")
        v.click_el(v.find_text(".note-card", "Ideas", 15))
        v.find(".ed .ln", 10)
        time.sleep(0.8)
        check(v.js("return document.querySelector('.ed').getAttribute('contenteditable')") == "false" and not v.js("return !!document.querySelector('.toolbar')"), "viewers get a read-only editor")
        check(not v.js("return !!document.querySelector('.note-icon.add')"), "viewers aren't offered to add an icon")
        v.js("document.querySelector('.ed').focus()")
        v.keys("HACK")
        time.sleep(0.4)
        check("HACK" not in editor_text(v), "viewer keystrokes are ignored")
        a.click_el(a.find_text(".tree-item", "Roadmap"))
        time.sleep(0.5)
        a.click(".note-head .tb-drop .icon-btn")
        a.click_el(a.find_text(".menu button", "Move to trash"))
        time.sleep(0.6)
        check("Roadmap" not in a.js("return Array.from(document.querySelectorAll('.tree-item .name')).map(e=>e.textContent)"), "trashing removes the note from the tree")
        a.click_el(a.find_text(".sb-link", "Trash"))
        a.click_el(a.find_text(".list-row .btn", "Restore", 10))
        time.sleep(0.6)
        check("Roadmap" in a.js("return Array.from(document.querySelectorAll('.tree-item .name')).map(e=>e.textContent)"), "restore brings it back")
        a.click_el(a.find_text(".tree-item", "Ideas"))
        time.sleep(0.5)
        a.click_el(a.find_text(".tree-item", "Roadmap"))
        time.sleep(4)
        a.click_el(a.find_text(".tree-item", "Ideas"))
        time.sleep(0.5)
        a.click(".note-head button[title='Version history']")
        time.sleep(1.5)
        check(a.js("return document.querySelectorAll('.h-item').length") >= 1, "a revision was stored after editing")
        a.click(".h-item")
        time.sleep(1)
        check("garden" in (a.js("return (document.querySelector('.h-preview .reading')||{}).textContent") or ""), "revisions decrypt for preview")
        a.chord(KEYS["escape"])
        # An update: the server restarts. The page says "Connecting", not
        # "Offline", and is back within seconds on its own.
        env.stop_server()
        time.sleep(0.5)
        check((a.js("return document.querySelector('.sync .lbl').textContent") or "") == "Connecting", "a restart shows connecting, not offline")
        env.start_server()
        a.wait("return (document.querySelector('.sync .lbl')||{}).textContent == 'Synced'", 8, "back after the restart")
        check(True, "back within seconds after a restart")
        # Offline editing across a crash.
        env.kill_server()
        time.sleep(1)
        a.js("const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();")
        a.keys(KEYS["enter"] + "written while offline")
        time.sleep(1)
        check((a.js("return document.querySelector('.sync .lbl').textContent") or "").startswith("Offline"), "offline state is shown with pending changes")
        env.start_server()
        a.wait("return (document.querySelector('.sync .lbl')||{}).textContent == 'Synced'", 60, "resync")
        v.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('written while offline')", 60, "viewer gets offline edit")
        check(True, "offline edits sync after reconnecting")
        check(not severe_logs(a, v), "no browser errors")
    finally:
        a.close()
        v.close()


def test_mobile(env):
    m = Browser(390, 844)
    try:
        signup(m, uniq("mo"))
        time.sleep(0.6)
        check(not m.js("return getComputedStyle(document.querySelector('.panel') || document.body).position == 'fixed' && !!document.querySelector('.note-body.overlay')"), "side panel does not cover the note on phones")
        m.shot("mobile")
        # The toolbar scrolls sideways; its menus still show whole.
        m.click(".tb[title='Heading']")
        hit = m.js("const b = [...document.querySelectorAll('.tb-drop .menu button')].find(x => x.textContent.includes('Heading 1'));"
                   "if (!b) return false; const r = b.getBoundingClientRect();"
                   "const e = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2); return !!e && b.contains(e);")
        check(hit, "the toolbar's menus show whole on a phone")
        m.chord(KEYS["escape"])
        # The header doesn't make the page scroll sideways: its row scrolls on its own.
        sizes = m.js("""const m = document.querySelector('.main'), r = document.querySelector('.note-head .head-row');
            return [m.scrollWidth <= m.clientWidth, getComputedStyle(r).overflowX];""")
        check(sizes == [True, "auto"], f"the page doesn't scroll sideways, the header's row would ({sizes})")
        m.click(".note-head .icon-btn[title=More]")
        hit = m.js("const b = [...document.querySelectorAll('.note-head .menu button')].pop();"
                   "if (!b) return false; const r = b.getBoundingClientRect();"
                   "const e = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2); return !!e && b.contains(e);")
        check(hit, "the header's menus show whole on a phone")
        m.chord(KEYS["escape"])
        # The side panel covers the note: what is chosen in it, or a tap beside it, closes it.
        panel = ".note-head .icon-btn[title^='Side panel']"
        m.click(panel)
        m.find(".note-body.overlay .panel-item.outline", 10)
        m.js("[...document.querySelectorAll('.panel-item.outline')].pop().click()")
        m.wait("return !document.querySelector('.note-body.overlay') && document.querySelector('.main').scrollTop > 300", 5,
               "the panel closes and the note scrolls")
        check(True, "a heading chosen in the side panel closes it and shows the heading")
        m.click(panel)
        m.find(".note-body.overlay .panel", 10)
        m.js("document.elementFromPoint(20, 400).click()")
        m.wait("return !document.querySelector('.note-body.overlay')", 5, "the panel closes")
        check(True, "a tap beside the side panel closes it")
        # The page is what shows of the window (an iPhone's keyboard covers
        # the page instead of making it shorter, and slides it up).
        app_box = """const a = document.querySelector('.app').getBoundingClientRect();
            return [Math.round(a.top), Math.round(a.height), document.documentElement.clientHeight,
                    getComputedStyle(document.documentElement).getPropertyValue('--visible-h').trim()];"""
        fit = m.js(app_box)
        check(fit[0] == 0 and fit[1] == fit[2] and fit[3] == f"{fit[2]}.0px", f"the app is what shows of the window ({fit})")
        # The window's own scroll (the keyboard's, on an iPhone) is undone.
        slid = m.js("""const tall = document.createElement('div'); tall.id = 'tall'; tall.style.height = '3000px';
            document.body.append(tall); window.scrollTo(0, 400); return window.scrollY;""")
        m.wait("return window.scrollY == 0 && document.querySelector('.app').getBoundingClientRect().top == 0", 5,
               "the window's scroll is undone")
        m.js("document.getElementById('tall').remove()")
        check(slid == 400, f"a scrolled window comes back, header and all (it was at {slid})")
        # Pinch-zoomed in, what shows is a part of the page: the page keeps its size.
        cdp(m, "Emulation.setPageScaleFactor", {"pageScaleFactor": 2})
        try:
            m.wait("return visualViewport.scale == 2", 5, "zoomed in")
            time.sleep(0.3)
            zoomed = m.js(app_box)
        finally:
            cdp(m, "Emulation.setPageScaleFactor", {"pageScaleFactor": 1})
        check(zoomed[:3] == fit[:3], f"zoomed in, the app keeps its size ({zoomed}, {fit})")
        m.click(".note-head .mobile-only")
        time.sleep(0.4)
        check(m.js("return document.querySelector('.app').classList.contains('drawer')"), "sidebar opens as a drawer")
        m.shot("mobile-drawer")
        # An entry's menu shows whole, over the drawer.
        m.click(".tree-row .tree-more")
        m.find(".tree-menu", 5)
        hit = m.js("const m = document.querySelector('.tree-menu'), r = m.getBoundingClientRect(), b = [...m.querySelectorAll('button')].pop();"
                   "const l = b.getBoundingClientRect(), e = document.elementFromPoint(l.left + l.width / 2, l.top + l.height / 2);"
                   "return r.left >= 0 && r.right <= innerWidth && r.bottom <= innerHeight && !!e && b.contains(e);")
        check(hit, "the file tree's menus show whole on a phone")
        m.chord(KEYS["escape"])
    finally:
        m.close()


ANDROID_UA = ("Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) "
              "Chrome/156.0.0.0 Mobile Safari/537.36")
IPHONE_UA = ("Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 "
             "(KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1")
# An iPad's Safari says it is a Mac.
MAC_SAFARI_UA = ("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 "
                 "(KHTML, like Gecko) Version/18.0 Safari/605.1.15")

# Stands in for the browser's dialog (it can't be answered here): the
# event boot.js keeps, answering `outcome`.
FAKE_DIALOG = """const outcome = arguments[0]; window.__dialogs = 0;
    window.notekprHomeScreen = { prompt() { window.__dialogs++; return Promise.resolve({ outcome }); } };"""


def test_home_screen(env):
    """A phone's sign-in screen offers to add notekpr to the home screen:
    one tap opens Android's dialog, an iPhone or iPad gets the steps. Not on
    a computer, nor in notekpr opened from the home screen."""
    offer = "return !!document.querySelector('.home-offer')"

    def sign_in_page(b):
        b.go(env.url)
        b.find(".auth-card h1", 20)
        time.sleep(0.3)

    b = Browser(390, 844)
    try:
        sign_in_page(b)
        check(not b.js(offer), "a computer isn't offered it")
        # Chromium says notekpr can go on the home screen, without a service
        # worker; boot.js keeps that for the offer.
        b.wait("return !!window.notekprHomeScreen && window.notekprHomeScreen.type === 'beforeinstallprompt'", 20,
               "the browser's event")
        check(True, "boot.js keeps the browser's beforeinstallprompt")

        cdp(b, "Emulation.setUserAgentOverride", {"userAgent": ANDROID_UA})
        sign_in_page(b)
        b.find(".home-offer", 10)
        check("Add it first, then sign in there" in b.text(".home-offer"), "Android: offered on the sign-in screen")
        b.shot("home-screen-android")
        add = lambda: b.click_el(b.find_text(".home-offer button", "Add to home screen"))
        b.wait("return !!window.notekprHomeScreen", 20, "the browser's event")
        b.js(FAKE_DIALOG, "dismissed")
        add()
        b.wait("return window.__dialogs === 1", 5, "the dialog")
        time.sleep(0.3)
        check(b.js(offer) and not b.js("return !!document.querySelector('.home-offer .steps')"),
              "one tap opens the browser's dialog; said no to, the offer stays")
        add()
        b.find(".home-offer .steps", 5)
        check("Add to Home screen" in b.text(".home-offer .steps") and b.js("return window.__dialogs") == 1,
              "a dialog opens once: then the steps for the browser's menu")
        b.click_el(b.find_text(".home-offer button", "Done"))
        b.wait("return !document.querySelector('.home-offer')", 5, "the offer goes")
        sign_in_page(b)
        check(not b.js(offer), "put away, it stays away in this browser")

        b.js("localStorage.removeItem('notekpr.homescreen')")
        sign_in_page(b)
        b.wait("return !!window.notekprHomeScreen", 20, "the browser's event")
        b.js(FAKE_DIALOG, "accepted")
        add()
        b.find_text(".home-offer", "Added", 5)
        check(True, "added from the dialog: it says so")
        sign_in_page(b)
        check(not b.js(offer), "once added, it isn't offered again")

        b.js("localStorage.removeItem('notekpr.homescreen')")
        cdp(b, "Emulation.setUserAgentOverride", {"userAgent": IPHONE_UA})
        # Opened from the home screen: Chromium can't pretend display-mode:
        # standalone, but an iPhone's Safari also says so itself.
        flag = cdp(b, "Page.addScriptToEvaluateOnNewDocument",
                   {"source": "Object.defineProperty(navigator, 'standalone', { value: true })"})
        sign_in_page(b)
        check(not b.js(offer), "not offered in notekpr opened from the home screen")
        cdp(b, "Page.removeScriptToEvaluateOnNewDocument", {"identifier": flag["identifier"]})

        sign_in_page(b)
        b.find(".home-offer", 10)
        b.js("window.notekprHomeScreen = null")  # Safari has no dialog for it
        add()
        b.find(".home-offer .steps", 5)
        steps = b.text(".home-offer .steps")
        check("Add to Home Screen" in steps and "Open as Web App" in steps
              and b.js("return !!document.querySelector('.home-offer .steps svg')"),
              "iPhone: the steps, with Safari's Share icon")
        b.shot("home-screen-iphone")
        b.click_el(b.find_text(".home-offer button", "Done"))
        b.js("localStorage.removeItem('notekpr.homescreen')")

        cdp(b, "Emulation.setUserAgentOverride", {"userAgent": MAC_SAFARI_UA})
        sign_in_page(b)
        check(not b.js(offer), "a Mac isn't offered it")
        cdp(b, "Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
        sign_in_page(b)
        b.find(".home-offer", 10)
        b.click_el(b.find_text(".home-offer button", "Not now"))
        b.wait("return !document.querySelector('.home-offer')", 5, "the offer goes")
        sign_in_page(b)
        check(not b.js(offer), "an iPad (Safari says it is a Mac, with a touch screen) is offered it; Not now puts it away")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_ui_basics(env):
    b = Browser()
    try:
        signup(b, uniq("uma"))
        b.click(".vault-btn")
        b.find(".vault-menu", 5)
        b.click(".note-title")
        time.sleep(0.3)
        check(not b.js("return !!document.querySelector('.vault-menu')"), "a menu closes on a click outside it")
        b.click(".user-btn")
        b.find(".menu.up", 5)
        b.chord(KEYS["escape"])
        time.sleep(0.3)
        check(not b.js("return !!document.querySelector('.menu.up')"), "Escape closes an open menu")
        # Help from inside the editor, a modal dialog that keeps the focus.
        b.js("const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();")
        before = editor_text(b)
        b.chord(KEYS["ctrl"], "/")
        # Keys typed right away go to the dialog, not to the note behind it.
        b.keys(KEYS["tab"] * 12)
        b.find(".modal[aria-modal=true]", 5)
        check(True, "Ctrl+/ opens the shortcut help from the editor")
        check(b.js("return document.querySelector('.modal').contains(document.activeElement)"), "Tab stays inside the dialog")
        check(editor_text(b) == before, "keys typed as it opens don't reach the note")
        b.chord(KEYS["escape"])
        time.sleep(0.3)
        check(b.js("return !!document.activeElement.closest('.ed')"), "closing the dialog gives the focus back")
        # Tab in the title goes on to the text, past the toolbar; Shift+Tab still goes back.
        b.js("const t=document.querySelector('.note-title'); t.focus(); t.select();")
        b.keys("Agenda" + KEYS["tab"])
        time.sleep(0.3)
        check(b.js("return !!document.activeElement.closest('.ed')") and b.js("return document.querySelector('.note-title').value") == "Agenda",
              "Tab in the title moves on to the text")
        b.js("document.querySelector('.note-title').focus()")
        b.chord(KEYS["shift"], KEYS["tab"])
        check(b.js("return document.activeElement.classList.contains('note-icon')"), "Shift+Tab in the title goes back to the icon")
        # [[Note#Heading]] opens the note at that heading.
        paste = "const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();" \
                "const dt = new DataTransfer(); dt.setData('text/plain', arguments[0]); ed.dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));"
        new_note(b, "Plan", "")
        b.js(paste, "intro\n" + "filler\n" * 120 + "## Next steps\nship it")
        time.sleep(0.8)
        new_note(b, "Links", "")
        b.js(paste, "see [[Plan#Next steps]]")
        time.sleep(0.8)
        b.chord(KEYS["ctrl"], "e")
        b.click("article.reading a.wl[data-heading]")
        b.wait("return document.querySelector('.note-title') && document.querySelector('.note-title').value === 'Plan'", 10, "Plan opens")
        b.wait("const h = Array.from(document.querySelectorAll('article.reading h2')).find(h => h.textContent.includes('Next steps'));"
               "return h && h.getBoundingClientRect().top >= 0 && h.getBoundingClientRect().top < innerHeight", 10, "the heading in view")
        check(True, "a link to a heading opens the note at that heading")
        b.chord(KEYS["ctrl"], "e")
        # However far down a long note, its header and toolbar stay at the top.
        b.js("const m = document.querySelector('.main'); m.scrollTop = m.scrollHeight;")
        time.sleep(0.3)
        check(b.js("return document.querySelector('.main').scrollTop > innerHeight"
                   " && document.querySelector('.note-head').getBoundingClientRect().top === 0"
                   " && document.querySelector('.toolbar-wrap').getBoundingClientRect().top > 0"),
              "the header and toolbar stay at the end of a long note")
        # A favorite's star reads as on at a glance: filled, with a tooltip to undo it.
        star = "return (x => [x.getAttribute('aria-pressed'), x.title, getComputedStyle(x.querySelector('svg')).fill])" \
               "(document.querySelector(\".note-head button[aria-label='Favorite']\"))"
        pressed, title, fill = b.js(star)
        check(pressed == "false" and title == "Add to favorites" and fill == "none", "a note that isn't a favorite has an outlined star")
        b.click(".note-head button[aria-label='Favorite']")
        b.wait("return document.querySelector(\".note-head button[aria-label='Favorite']\").getAttribute('aria-pressed') === 'true'", 5, "the star on")
        pressed, title, fill = b.js(star)
        check(title == "Remove from favorites" and fill != "none", "a favorite's star is filled")
        b.wait("return Array.from(document.querySelectorAll('.sb-section')).some(x => x.querySelector('.sb-label')?.textContent === 'Favorites' && x.textContent.includes('Plan'))",
               5, "Plan under Favorites")
        order = b.js("return Array.from(document.querySelectorAll('.sb-scroll > .sb-section'))"
                     ".map(x => x.classList.contains('sb-quick') ? 'quick' : x.classList.contains('sb-drawings') ? 'drawings'"
                     " : x.querySelector('.sb-label')?.textContent).slice(0, 3)")
        check(order == ["quick", "drawings", "Favorites"], f"Favorites come below the Quick notes and Drawings entries ({order})")
        b.click(".note-head button[aria-label='Favorite']")
        b.wait("return document.querySelector(\".note-head button[aria-label='Favorite']\").getAttribute('aria-pressed') === 'false'", 5, "the star off")
        unlabelled = b.js("return Array.from(document.querySelectorAll('button')).filter(x => !x.textContent.trim() && !x.getAttribute('aria-label')).length")
        check(unlabelled == 0, f"icon buttons have accessible names ({unlabelled} without)")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_new_page_at_top(env):
    b = Browser()
    paste = "const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();" \
            "const dt = new DataTransfer(); dt.setData('text/plain', arguments[0]); ed.dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));"
    scroll = "return document.querySelector('.main').scrollTop"
    # The title below the sticky header, and above the sticky toolbar.
    title_shows = """const t = document.querySelector('.note-title').getBoundingClientRect(),
        h = document.querySelector('.note-head').getBoundingClientRect(), bar = document.querySelector('.toolbar-wrap');
        return t.top >= h.bottom - 1 && (!bar || t.bottom <= bar.getBoundingClientRect().top + 1)"""
    def far_down():
        b.js("const m = document.querySelector('.main'); m.scrollTop = m.scrollHeight;")
        time.sleep(0.3)
        check(b.js(scroll) > 1000, "far down a long note")
    try:
        signup(b, uniq("tess"))
        new_note(b, "Long", "")
        b.js(paste, "intro\n" + "filler\n" * 150 + "the end")
        time.sleep(0.8)
        far_down()
        b.click(".sb-actions .btn.primary")
        b.wait("return document.querySelector('.note-title')?.value === 'Untitled' && document.activeElement?.classList.contains('note-title')",
               10, "the new note's title, focused")
        time.sleep(0.3)
        check(b.js(scroll) == 0 and b.js(title_shows), "a new note made far down a long one opens at its top, its title in view")
        b.click_el(b.find_text(".tree-item", "Long", 5))
        b.wait("return document.querySelector('.note-title')?.value === 'Long'", 10, "Long open")
        far_down()
        b.click_el(b.find_text(".tree-item", "Welcome", 5))
        b.wait("return document.querySelector('.note-title')?.value === 'Welcome'", 10, "Welcome open")
        time.sleep(0.3)
        check(b.js(scroll) == 0, "so does another note opened from the tree")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_graph(env):
    b = Browser()
    canvas = ".graph-page canvas"
    data = lambda css, key: "return (document.querySelector('" + css + "') || {dataset: {}}).dataset." + key
    try:
        signup(b, uniq("gil"))
        new_note(b, "Garden", "Plant [[Tomatoes]], see [[Compost]]")
        new_note(b, "Tomatoes", "Needs [[Compost]] and back to [[Garden]]")
        new_note(b, "Compost", "Scraps")
        new_note(b, "Trips", "Lisbon")
        b.click(".sb-graph")
        b.find(canvas, 10)
        b.wait(data(canvas, "edges") + " === '3'", 10, "the links")
        listed = b.js("return Array.from(document.querySelectorAll('.graph-page .graph-list button')).map(e => e.textContent)")
        check(b.js(data(canvas, "nodes")) == "5" and all(any(l.startswith(n + " (") for l in listed) for n in ["Garden", "Tomatoes", "Compost", "Trips", "Welcome"]),
              "the graph shows every note and the links between them")
        check("Garden (2 links)" in listed and "Compost (2 links)" in listed, "a link counts once whichever way it goes")
        b.click(".graph-orphans input")
        b.wait(data(canvas, "nodes") + " === '3'", 5, "only linked notes")
        check(True, "unlinked notes can be hidden")
        b.click(".graph-orphans input")
        # One note left: once laid out it is in the middle, where we click.
        b.js("const i = document.querySelector('.graph-filter'); i.value = 'tomat'; i.dispatchEvent(new Event('input'))")
        b.wait(data(canvas, "nodes") + " === '1'", 5, "the filter")
        time.sleep(1.5)
        b.click_at(canvas)
        b.wait("return (document.querySelector('.note-title') || {}).value === 'Tomatoes'", 10, "the note opens")
        check(True, "the filter narrows the graph, and clicking a note opens it")
        b.wait(data(".local-graph canvas", "nodes") + " === '3'", 10, "the local graph")
        check(True, "the side panel shows the note and its neighbours")
        b.chord(KEYS["ctrl"], "g")
        b.wait("return location.pathname.endsWith('/graph')", 5, "Ctrl+G")
        check(True, "Ctrl+G opens the graph")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_note_width(env):
    """Notes from narrow to wide: a default (this browser's, or the same on
    all devices) and a note's own width, only for whoever chose it."""
    b = Browser(1900, 900)
    width = "return Math.round(document.querySelector('.note-main').getBoundingClientRect().width)"
    # All the room there is: beside the sidebar and the side panel.
    room = "return Math.round(document.querySelector('.note-body').getBoundingClientRect().width" \
           " - (document.querySelector('.note-body > .panel')?.getBoundingClientRect().width || 0))"
    slide = "const i = document.querySelector(arguments[0]); i.value = arguments[1]; i.dispatchEvent(new Event('input', {bubbles: true}));"

    def settings():
        b.js("history.pushState(null, '', '/settings/editor'); dispatchEvent(new PopStateEvent('popstate'));")
        b.find(".width-prefs input[type=range]", 10)

    def note_is(px, what):
        b.wait(f"return Math.abs(({width[7:]}) - {px}) <= 1", 5, what)
        check(True, what)

    try:
        signup(b, uniq("wendy"))
        new_note(b, "Wide table", "lots of columns")
        note = b.js("return location.pathname")
        full = b.js(room)
        check(b.js(width) == 820 and full > 1200, f"notes are narrow by default (of {full}px)")
        half = 820 + (full - 820) / 2
        settings()
        b.js(slide, ".width-prefs input", "50")
        check(b.text(".width-prefs .width-value") == "50%", "Settings has a slider from narrow to wide")
        b.js("history.back()")
        note_is(half, "notes are halfway between narrow and wide")
        # A note's own width, from its ⋯ menu.
        b.click(".note-head button[aria-label='More']")
        b.find(".menu-width input", 5)
        b.js(slide, ".menu-width input", "100")
        note_is(full, "the ⋯ menu makes this note wide")
        check(b.js("return !!document.querySelector('.menu-width')"), "and stays open to see it change")
        check(b.text(".menu-width .width-default") == "Use the default (50%)", "it offers the default back")
        check(b.js("return [document.querySelector('.menu-width .width-end.on')?.textContent, document.querySelector('.menu-width .width-value').textContent]") == ["Wide", ""],
              "at an end of the slider, its word lights up")
        b.shot("note-width-menu")
        b.chord(KEYS["escape"])
        b.chord(KEYS["ctrl"], "\\")
        b.wait("return !document.querySelector('.note-body > .panel')", 5, "the side panel closes")
        note_is(b.js(room), "wide takes the side panel's room when it closes")
        b.chord(KEYS["ctrl"], "\\")
        b.find(".note-body > .panel", 5)
        new_note(b, "Short", "a few words")
        note_is(half, "other notes keep the default")
        b.click(".note-head button[aria-label='More']")
        b.find(".menu-width input", 5)
        check(b.js("return !document.querySelector('.menu-width .width-default')"), "a note without its own width has nothing to undo")
        b.chord(KEYS["escape"])
        # The same default on all devices: synced, so a browser without its
        # own settings (here: this one, forgotten) uses it too.
        settings()
        b.click(".width-shared")
        time.sleep(3)  # the settings are saved after a moment
        b.js("localStorage.removeItem('notekpr.ui'); location.reload()")
        b.find(".width-prefs input[type=range]", 20)
        b.wait("return document.querySelector('.width-shared').checked", 10, "the setting synced")
        check(b.text(".width-prefs .width-value") == "50%", "a default shared by all devices reaches a new browser")
        b.go(env.url + note[1:])
        b.find(".note-main .ed .ln", 20)
        note_is(b.js(room), "a note's own width is synced too")
        b.click(".note-head button[aria-label='More']")
        b.click(".menu-width .width-default")
        note_is(half, "Use the default undoes it")
        check(b.js("return !!document.querySelector('.menu-width') && !document.querySelector('.menu-width .width-default')"), "the menu stays open, with nothing left to undo")
        b.chord(KEYS["escape"])
        # Back to this browser's own: it keeps the width it had.
        settings()
        b.click(".width-shared")
        b.wait("return !document.querySelector('.width-shared').checked", 5, "not shared")
        check(b.text(".width-prefs .width-value") == "50%" and '"note_width":50' in b.js("return localStorage.getItem('notekpr.ui')"),
              "a browser keeps the shared width as its own when it stops sharing it")
        b.shot("note-width-settings")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()
