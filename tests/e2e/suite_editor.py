"""Browser tests: the editor — tables, code blocks, Vim keys, line
numbers, bullets, the mouse, safety, dates, HTML, callouts, math, diagrams,
colors. suite.py runs them (TESTS)."""
import time

import wd
from common import uniq, check, severe_logs, new_note, SELECT_TEXT
from wd import Browser, KEYS, editor_text, signup


def test_tables(env):
    b = Browser()
    try:
        signup(b, uniq("tia"))
        new_note(b, "Budget", "")
        # Typing a table: Enter after the delimiter row starts a row, Tab moves between cells.
        b.keys("| Item | Cost |" + KEYS["enter"] + "| :--- | ---: |" + KEYS["enter"])
        b.keys("Bread")
        b.chord(KEYS["tab"])
        b.keys("3")
        b.chord(KEYS["tab"])
        b.keys("Milk")
        b.chord(KEYS["tab"])
        b.keys("2")
        time.sleep(0.6)
        check(editor_text(b) == "| Item | Cost |\n| :--- | ---: |\n| Bread | 3 |\n| Milk | 2 |", "Enter and Tab build table rows")
        b.shot("tables-editing")
        cell = "Array.from(document.querySelectorAll('.ed .ln.table'))"
        check(b.js(f"return {cell}.every(r => getComputedStyle(r).display === 'table-row' || r.classList.contains('tdl'))"), "rows are laid out as a table")
        check(b.js("return getComputedStyle(document.querySelector('.ed .ln.tdl')).display") == "none", "the delimiter row is hidden")
        lefts = b.js(f"return {cell}.filter(r => !r.classList.contains('tdl')).map(r => Math.round(r.querySelectorAll('.td')[1].getBoundingClientRect().left))")
        check(len(set(lefts)) == 1, f"columns line up ({lefts})")
        check(b.js("return getComputedStyle(document.querySelectorAll('.ed .ln.table .td')[1]).textAlign") == "right", "column alignment from the delimiter row")
        check(b.js("return getComputedStyle(document.querySelector('.ed .ln.th .td')).fontWeight") >= "600", "header row is bold")
        b.chord(KEYS["enter"])
        b.chord(KEYS["enter"])
        b.keys("Total: 5")
        time.sleep(0.6)
        check(editor_text(b).endswith("| Milk | 2 |\n\nTotal: 5"), "Enter on an empty row ends the table")
        b.shot("tables")
        # A line break (`<br>`) in a cell breaks the line there in the editor
        # too; its tag shows only on the caret's row.
        b.keys(KEYS["enter"] + KEYS["enter"] + "| Day | Plan |" + KEYS["enter"] + "| --- | --- |" + KEYS["enter"] + "Friday")
        b.chord(KEYS["tab"])
        b.keys("Market<br>Alfama")
        b.chord(KEYS["enter"])
        b.chord(KEYS["enter"])
        b.keys("Done")
        time.sleep(0.6)
        check(editor_text(b).endswith("Total: 5\n\n| Day | Plan |\n| --- | --- |\n| Friday | Market<br>Alfama |\n\nDone"), "typed a cell with a line break")
        cell = """const c = [...document.querySelectorAll('.ed .ln.table .tc')].find(c => c.textContent.includes('Market'));
            const box = w => { const t = document.createTreeWalker(c, NodeFilter.SHOW_TEXT);
                for (let n; (n = t.nextNode());) if (n.data.includes(w)) {
                    const r = document.createRange(); r.selectNodeContents(n); return r.getBoundingClientRect(); } };
            return [Math.round(box('Alfama').top - box('Market').bottom), Math.round(c.querySelector('.brk').getBoundingClientRect().width)];"""
        below, tag = b.js(cell)
        check(below >= 0 and tag == 0, f"away from the caret the cell breaks at <br>, its tag hidden (next line {below}px below, tag {tag}px)")
        b.chord(KEYS["up"])
        b.chord(KEYS["up"])
        time.sleep(0.3)
        below, tag = b.js(cell)
        check(below >= 0 and tag > 0, f"on the caret's row the tag shows and the cell still breaks (next line {below}px below, tag {tag}px)")
        b.shot("tables-line-break")
        # A column's width: drag the line on its right, in the editor...
        first = "[...document.querySelectorAll('.ed .ln.table.th')][0]"
        edge = f"""const c = {first}.querySelector('.td'), r = c.getBoundingClientRect();
            return [Math.round(r.right - 1), Math.round(r.top + r.height / 2), Math.round(c.querySelector('.tc').getBoundingClientRect().width)];"""
        x, y, w0 = b.js(edge)
        mouse_drag(b, x, y, 80)
        time.sleep(0.6)
        text = editor_text(b)
        line = text.split("\n")[0]
        set_w = int(line.split()[2]) if line.startswith("<!-- widths: ") else 0
        check(abs(set_w - (w0 + 80)) <= 2 and line == f"<!-- widths: {set_w} auto -->" and text.split("\n")[1] == "| Item | Cost |",
              f"dragging a column's edge sets its width in a line above the table ({line!r}, was {w0}px)")
        widths = b.js("""return [...document.querySelectorAll('.ed .ln.table:not(.tdl)')].slice(0, 3)
            .map(r => Math.round(r.querySelector('.tc').getBoundingClientRect().width));""")
        check(widths == [set_w] * 3, f"the column is that wide in every row ({widths})")
        check(b.js("return document.querySelector('.ed .ln.html').getBoundingClientRect().height") == 0, "the widths line doesn't show away from the caret")
        # ... double-click it: as wide as its text again.
        x, y, _ = b.js(edge)
        mouse_double_click(b, x, y)
        time.sleep(0.6)
        check(editor_text(b).startswith("| Item | Cost |"), "double-clicking the edge lets the column fit its text again")
        # In the reading view too.
        b.click(".seg button[title^='Reading']")
        b.wait("return document.querySelectorAll('.reading table').length === 2", 10, "reading view tables")
        r = b.js("""const c = document.querySelectorAll('.reading table')[1].querySelector('th:last-child'), r = c.getBoundingClientRect();
            return [Math.round(r.right - 1), Math.round(r.top + r.height / 2), Math.round(c.querySelector('.tc').getBoundingClientRect().width)];""")
        mouse_drag(b, r[0], r[1], 60)
        b.wait("return document.querySelectorAll('.reading table')[1].querySelector('.tc[style]') !== null", 10, "the width in the reading view")
        text = editor_text(b)
        check("\n<!-- widths: auto " in text and " -->\n| Day | Plan |" in text, "dragging in the reading view sets the width too")
        tc = b.js("return [...document.querySelectorAll('.reading table')[1].querySelectorAll('tr')].map(r => Math.round(r.lastElementChild.querySelector('.tc').getBoundingClientRect().width))")
        check(len(set(tc)) == 1 and abs(tc[0] - (r[2] + 60)) <= 2, f"and its column is that wide ({tc}, was {r[2]}px)")
        b.shot("tables-widths-reading")
        b.click(".seg button[title='Live preview']")
        # The text changing during a drag (here: typing; as well someone
        # else's edit) drops it: the table may not be where it was.
        b.click_el(b.find_text(".ed .ln", "Done"))
        b.chord(KEYS["end"])
        x, y, w0 = b.js(edge)
        mouse = [{"type": "pointerMove", "origin": "viewport", "x": x, "y": y}, {"type": "pointerDown", "button": 0},
                 {"type": "pointerMove", "origin": "viewport", "x": x + 50, "y": y, "duration": 50},
                 {"type": "pause"}, {"type": "pause"}, {"type": "pointerUp", "button": 0}]
        typing = [{"type": "pause"}, {"type": "pause"}, {"type": "pause"},
                  {"type": "keyDown", "value": "!"}, {"type": "keyUp", "value": "!"}, {"type": "pause"}]
        wd.req("POST", b.p("/actions"), {"actions": [
            {"type": "pointer", "id": "mouse", "parameters": {"pointerType": "mouse"}, "actions": mouse},
            {"type": "key", "id": "kb", "actions": typing}]})
        time.sleep(0.6)
        text = editor_text(b)
        check(text.endswith("Done!") and text.startswith("| Item | Cost |"), f"a drag during which the text changed changes no width ({text[:30]!r}…{text[-8:]!r})")
        check(b.js(f"return {first}.querySelector('.tc').hasAttribute('style')") is False, "and the width it showed goes")
        check(not severe_logs(b), "no browser errors")
        tables_on_a_phone()
    finally:
        b.close()


def mouse_drag(b, x, y, dx, steps=4):
    """Drag with the mouse from (`x`, `y`) in the window, `dx` to the right."""
    acts = [{"type": "pointerMove", "origin": "viewport", "x": x, "y": y}, {"type": "pointerDown", "button": 0}]
    for i in range(1, steps + 1):
        acts.append({"type": "pointerMove", "origin": "viewport", "x": x + dx * i // steps, "y": y, "duration": 30})
    acts.append({"type": "pointerUp", "button": 0})
    wd.req("POST", b.p("/actions"), {"actions": [{"type": "pointer", "id": "mouse", "parameters": {"pointerType": "mouse"}, "actions": acts}]})


def mouse_double_click(b, x, y):
    click = [{"type": "pointerDown", "button": 0}, {"type": "pointerUp", "button": 0}]
    wd.req("POST", b.p("/actions"), {"actions": [{"type": "pointer", "id": "mouse", "parameters": {"pointerType": "mouse"},
        "actions": [{"type": "pointerMove", "origin": "viewport", "x": x, "y": y}] + click + click}]})


def tables_on_a_phone():
    """A table wider than a phone keeps readable columns and scrolls
    sideways; the text around it still wraps at the screen's width."""
    m = Browser(390, 844)
    try:
        signup(m, uniq("tip"))
        m.click(".note-head .mobile-only")
        time.sleep(0.4)
        new_note(m, "Trip", "Who does what on the trip, and how to reach them before we leave." + KEYS["enter"])
        m.keys("| Name | Role | Email | Notes |" + KEYS["enter"] + "| --- | --- | --- | --- |" + KEYS["enter"])
        for i, cell in enumerate(["Alice Johnson", "Owner", "alice@example.com", "Plans the trip and books the hotels in advance",
                                  "Bob", "Editor", "bob@example.org", "Drives"]):
            if i:
                m.chord(KEYS["tab"])
            m.keys(cell)
        time.sleep(0.6)
        wrap = "document.querySelector('.ed-wrap')"
        caret_shows = f"""const c = getSelection().getRangeAt(0).getBoundingClientRect(), w = {wrap}.getBoundingClientRect();
            return c.height > 0 && c.left >= w.left && c.right <= w.right;"""
        check(m.js(f"return {wrap}.scrollLeft > 0") and m.js(caret_shows), "the text scrolls sideways to the caret in the table's last column")
        m.chord(KEYS["enter"])
        m.chord(KEYS["enter"])
        m.keys("See you there.")
        time.sleep(0.6)
        check(editor_text(m).endswith("| Bob | Editor | bob@example.org | Drives |\n\nSee you there."), "typed a wide table on a phone")
        check(m.js(caret_shows), "and back to the caret after the table")
        m.js(f"{wrap}.scrollLeft = 0")
        sizes = m.js(f"""const w = {wrap}, ln = [...document.querySelectorAll('.ed > .ln')];
            const rows = el => {{ const r = document.createRange(); r.selectNodeContents(el);
                return new Set([...r.getClientRects()].filter(x => x.width > 0).map(x => Math.round(x.top))).size; }};
            const tc = [...document.querySelectorAll('.ed .ln.table:not(.tdl) .tc')];
            const text = el => el.textContent.replace(/\\|/g, '').trim();
            return {{ scroll: w.scrollWidth, width: w.clientWidth, page: document.querySelector('.main').scrollWidth <= innerWidth,
                      para: ln[0].getBoundingClientRect().right <= w.getBoundingClientRect().right && rows(ln[0]) > 1,
                      words: tc.filter(c => !text(c).includes(' ')).map(c => rows(c)),
                      long: tc.filter(c => text(c).startsWith('Plans')).map(c => [rows(c), Math.round(c.getBoundingClientRect().width)])[0] }};""")
        check(sizes["scroll"] > sizes["width"], f"a table wider than the screen makes the text scroll sideways ({sizes['scroll']} > {sizes['width']})")
        check(sizes["page"], "the page itself doesn't scroll sideways")
        check(sizes["para"], "the line before the table still wraps at the screen's width")
        check(set(sizes["words"]) == {1}, f"no word in a cell is broken ({sizes['words']})")
        rows, width = sizes["long"]
        check(rows > 1 and width <= 12 * 17, f"a long cell wraps at a readable width ({rows} rows, {width}px)")
        m.shot("tables-phone")
        m.click(".seg button[title^='Reading']")
        m.find(".reading table", 10)
        reading = m.js("""const t = document.querySelector('.reading table');
            const rows = el => { const r = document.createRange(); r.selectNodeContents(el);
                return new Set([...r.getClientRects()].filter(x => x.width > 0).map(x => Math.round(x.top))).size; };
            return [t.scrollWidth > t.clientWidth, [...t.querySelectorAll('.tc')].filter(c => !c.textContent.includes(' ')).map(rows),
                    document.querySelector('.main').scrollWidth <= innerWidth];""")
        check(reading[0] and set(reading[1]) == {1} and reading[2], f"the reading view's table scrolls on its own, words whole ({reading})")
        m.shot("tables-phone-reading")
        check(not severe_logs(m), "no browser errors on the phone")
    finally:
        m.close()


def test_code_blocks(env):
    b = Browser()
    try:
        signup(b, uniq("cba"))
        new_note(b, "Scripts", "")
        # The toolbar inserts a block with the caret on the fence, for the language and options.
        b.click_el(b.find(".tb[title^='Code block']", 10))
        b.keys("bash title=deploy.sh hl=2")
        b.chord(KEYS["down"])
        b.keys('echo "hi"' + KEYS["enter"] + "curl -s $URL" + KEYS["enter"] + "  sleep 1")
        time.sleep(0.6)
        check(editor_text(b).startswith('```bash title=deploy.sh hl=2\necho "hi"\ncurl -s $URL\n  sleep 1\n```'), "the toolbar inserts a code block")
        check(b.text(".ed .ln.fo .code-title") == "deploy.sh", "the header shows the file name")
        check(b.text(".ed .ln.fo .code-lang") == "bash", "the header shows the language")
        check(b.js("return document.querySelectorAll('.ed .ln.code.chl').length") == 1
              and "echo" not in b.js("return document.querySelector('.ed .ln.code.chl').textContent"), "hl=2 highlights the second line")
        check(b.js("return getComputedStyle(document.querySelector('.ed .ln.code'), '::before').content") != "none", "code lines are numbered")
        check(b.js("return Array.from(document.querySelectorAll('.ed .ln.code .fn')).map(e => e.textContent).join(' ')") == "echo curl sleep", "commands are highlighted")
        check(b.js("return Array.from(document.querySelectorAll('.ed .igs')).map(e => e.className).join()") == "w igs ig1 iu2", "the indented line has a guide")
        check(b.js("return getComputedStyle(document.querySelector('.ed .igs')).position") == "absolute", "the guide is drawn beside the text")
        check(b.js("return document.querySelector('.ed .ln.code .va').textContent") == "$URL", "variables are highlighted")
        check(b.js("return document.querySelector('.ed .ln.fo').classList.contains('active') && document.querySelector('.ed .ln.fc').classList.contains('active')"),
              "with the caret in the block both fences show")
        b.shot("code-blocks-editing")
        # Away from the block only the header shows.
        b.chord(KEYS["ctrl"], KEYS["end"])
        b.keys(KEYS["enter"] + "after")
        time.sleep(0.4)
        check(not b.js("return document.querySelector('.ed .ln.fo').classList.contains('active')"), "away from the block its fences hide")
        check(b.js("return getComputedStyle(document.querySelector('.ed .ln.fo .mk')).fontSize") == "0px", "the fence's source is hidden")
        b.shot("code-blocks")
        # Copy buttons copy the code only, in the editor and the reading view.
        b.js("window.__copied = []; navigator.clipboard.writeText = t => { window.__copied.push(t); return Promise.resolve(); };")
        before = editor_text(b)
        b.click_el(b.find(".ed .code-copy", 5))
        b.wait("return window.__copied.length == 1", 5, "editor copy")
        check(b.js("return window.__copied[0]") == 'echo "hi"\ncurl -s $URL\n  sleep 1', "the editor's copy button copies the code")
        check(b.js("return document.querySelector('.ed .code-copy').classList.contains('copied')"), "the button shows it copied")
        check(editor_text(b) == before, "copying leaves the text alone")
        b.click(".seg button[title^='Reading']")
        b.find(".reading .codeblock", 10)
        check(b.text(".reading .code-title") == "deploy.sh", "the reading view shows the file name")
        check(b.js("return document.querySelectorAll('.reading .cl').length") == 3
              and b.js("return document.querySelectorAll('.reading .cl.chl').length") == 1, "the reading view numbers and highlights lines")
        check(b.js("return document.querySelectorAll('.reading .cl .igs').length") == 1, "the reading view draws indentation guides")
        b.click_el(b.find(".reading .code-copy", 5))
        b.wait("return window.__copied.length == 2", 5, "reading copy")
        check(b.js("return window.__copied[1]") == 'echo "hi"\ncurl -s $URL\n  sleep 1', "the reading view's copy button copies the code")
        b.shot("code-blocks-reading")
        # Line numbers can be turned off.
        b.js("history.pushState(null, '', '/settings/editor'); dispatchEvent(new PopStateEvent('popstate'));")
        b.click_el(b.find(".code-numbers-toggle", 10))
        b.wait("return document.documentElement.classList.contains('no-code-numbers')", 5, "numbers off")
        check(True, "the setting turns line numbers off")
        b.click_el(b.find(".code-numbers-toggle", 10))
        b.click_el(b.find(".code-guides-toggle", 10))
        b.wait("return document.documentElement.classList.contains('no-code-guides')", 5, "guides off")
        b.js("history.back()")
        b.find(".reading .cl .igs", 10)
        check(b.js("return getComputedStyle(document.querySelector('.reading .cl .igs')).display") == "none", "the setting turns indentation guides off")
        b.js("history.forward()")
        b.click_el(b.find(".code-guides-toggle", 10))
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_code_wrapping(env):
    b = Browser(1100, 900)
    try:
        signup(b, uniq("cwr"))
        new_note(b, "Long lines", "")
        long = "y = " + " + ".join(f"value{i}" for i in range(36))
        # Enter after the opening fence closes the block.
        b.keys("```py" + KEYS["enter"])
        time.sleep(0.3)
        check(editor_text(b) == "```py\n\n```", "Enter after an opening fence closes the block")
        b.keys("if x:" + KEYS["enter"] + "    " + long)
        b.chord(KEYS["ctrl"], KEYS["end"])
        b.keys(KEYS["enter"] + "after")
        time.sleep(0.6)
        check(editor_text(b) == f"```py\nif x:\n    {long}\n```\nafter", "typed a block with a long line")
        rows = """
            const lc = document.querySelectorAll('.ed .ln.code')[1].querySelector('.lc');
            const r = document.createRange(); r.selectNodeContents(lc);
            // The leftmost piece of each row.
            const rows = new Map();
            for (const x of r.getClientRects()) {
                const t = Math.round(x.top);
                rows.set(t, Math.min(rows.get(t) ?? Infinity, Math.round(x.left)));
            }
            const lefts = [...new Set(rows.values())];
            const tops = rows;
            const guide = lc.parentElement.querySelector('.igs').getBoundingClientRect();
            const ind = lc.parentElement.querySelector('.ind');
            const i = ind.getBoundingClientRect();
            return [tops.size, lefts, [guide.left, guide.right], [i.left, i.width, ind.textContent.length]];
        """
        n, lefts, guide, ind = b.js(rows)
        check(n > 1, f"a long line wraps by default ({n} rows)")
        check(len(lefts) == 1, f"wrapped rows start under the text, not under the indentation ({lefts})")
        # Measured against the code's own font: a guide drawn with another
        # width of a column (Chromium 154 took `ch` as 0.5em) drifts.
        column = ind[1] / ind[2]
        check(abs(guide[0] - (ind[0] + column / 2)) <= 1 and abs(guide[1] - lefts[0]) <= 1,
              f"the indentation guide is drawn half a column into the indentation and ends where the text starts ({guide}, {ind}, {lefts})")
        b.shot("code-wrapping")
        # wrap=false: the block scrolls sideways, its lines together.
        # Ctrl+Home reaches the fence even while it is hidden behind the header.
        b.chord(KEYS["ctrl"], KEYS["home"])
        b.chord(KEYS["end"])
        b.keys(" wrap=false")
        b.chord(KEYS["ctrl"], KEYS["end"])
        time.sleep(0.6)
        check(editor_text(b).startswith("```py wrap=false\n"), "Ctrl+Home goes to the fence: wrap=false after the language")
        n, lefts, guide, ind = b.js(rows)
        check(n == 1, f"wrap=false: the long line doesn't wrap ({n} rows)")
        lx = "Array.from(document.querySelectorAll('.ed .ln.code > .lx'))"
        widths = b.js(f"return {lx}.map(x => [x.scrollWidth, x.clientWidth])")
        check(widths[1][0] > widths[1][1], "the long line overflows")
        check(widths[0][0] == widths[1][0], f"every line of the block is as wide as its longest ({widths})")
        check(b.js(f"return {lx}.map(x => getComputedStyle(x).scrollbarWidth).join()") == "none,thin", "only the block's last line shows a scrollbar")
        b.js(f"{lx}[1].scrollLeft = 120")
        b.wait(f"return {lx}[0].scrollLeft == 120", 5, "the other line scrolls along")
        check(True, "scrolling one line scrolls the block")
        # Typing at the end of the long line: the block follows the caret.
        b.click_el(b.find(".ed > .ln:nth-child(3) .lc", 5))
        b.chord(KEYS["end"])
        b.keys(" + end")
        time.sleep(0.6)
        check(editor_text(b).splitlines()[2].endswith("value35 + end"), "typed at the end of the long line")
        offsets = b.js(f"return {lx}.map(x => x.scrollLeft)")
        check(offsets[1] > 120 and len(set(offsets)) == 1, f"the block scrolls to the caret, its lines together ({offsets})")
        b.shot("code-nowrap-editing")
        b.click(".seg button[title^='Reading']")
        b.find(".reading .codeblock.nowrap", 10)
        check(b.js("const p = document.querySelector('.reading pre.code'); return p.scrollWidth > p.clientWidth"), "the reading view scrolls an unwrapped block sideways")
        # The setting: blocks without wrap= follow it.
        b.js("history.pushState(null, '', '/settings/editor'); dispatchEvent(new PopStateEvent('popstate'));")
        b.click_el(b.find(".code-wrap-toggle", 10))
        b.wait("return document.documentElement.classList.contains('no-code-wrap')", 5, "wrapping off")
        check(True, "the setting turns wrapping off")
        b.click_el(b.find(".code-wrap-toggle", 10))
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_vim(env):
    b = Browser(1100, 700)
    try:
        signup(b, uniq("vim"))
        new_note(b, "Before", "the note before")
        new_note(b, "Long", KEYS["enter"].join(f"line {i}" for i in range(60)))
        b.js("history.pushState(null, '', '/settings/editor'); dispatchEvent(new PopStateEvent('popstate'));")
        b.find(".vim-toggle", 10)
        b.js("document.querySelector('.vim-toggle').scrollIntoView({block: 'center'})")
        b.click_el(b.find(".vim-toggle", 10))
        b.js("history.back()")
        b.find(".ed.vim-normal", 10)
        b.click_el(b.find(".ed > .ln:nth-child(3)", 5))
        time.sleep(0.3)
        b.wait("return !!document.querySelector('.vim-cursor')", 5, "a block cursor")
        check(True, "normal mode shows a block cursor")
        # Where the caret is, and where the toolbar covering the text ends.
        where = """
            const r = getSelection().getRangeAt(0).getBoundingClientRect();
            const tb = document.querySelector('.toolbar-wrap').getBoundingClientRect();
            return [r.top, r.bottom, tb.bottom, innerHeight, document.querySelector('.main').scrollTop];
        """
        b.keys("G")
        time.sleep(0.4)
        top, bottom, covered, vh, _ = b.js(where)
        check(top >= covered and bottom <= vh, f"G: the last line shows ({top}, {bottom}, {covered}, {vh})")
        # Going up line by line, the caret never hides under the toolbar.
        hidden = []
        for _ in range(40):
            b.keys("k")
            time.sleep(0.05)
            top, _, covered, _, _ = b.js(where)
            if top < covered:
                hidden.append(round(covered - top))
        check(not hidden, f"k: the caret stays below the toolbar ({hidden})")
        b.keys("gg")
        time.sleep(0.4)
        check(b.js(where)[4] == 0, "gg: up to the top, where the title shows")
        b.chord(KEYS["ctrl"], "d")
        time.sleep(0.4)
        check(b.js(where)[4] > 0, "Ctrl+D scrolls down")
        # Ctrl+O: back through the jumps, then to the note before.
        for _ in range(6):
            if b.js("return document.querySelector('.note-title')?.value") == "Before":
                break
            b.chord(KEYS["ctrl"], "o")
            time.sleep(0.4)
        check(b.js("return document.querySelector('.note-title')?.value") == "Before", "Ctrl+O ends in the note before")
        check(not b.js("return !!document.querySelector('.modal')"), "Ctrl+O in normal mode doesn't open the quick switcher")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_line_numbers(env):
    b = Browser(1100, 800)
    try:
        signup(b, uniq("lnum"))
        body = KEYS["enter"].join(["first", "## A heading", "", "a paragraph long enough to wrap " * 4, "last"])
        new_note(b, "Numbered", body)
        left = "return document.querySelector('.ed > .ln').getBoundingClientRect().left"
        before = b.js(left)
        b.js("history.pushState(null, '', '/settings/editor'); dispatchEvent(new PopStateEvent('popstate'));")
        b.find(".line-numbers-toggle", 10)
        b.js("document.querySelector('.line-numbers-toggle').scrollIntoView({block: 'center'})")
        b.click_el(b.find(".line-numbers-toggle", 10))
        b.wait("return document.documentElement.classList.contains('line-numbers')", 5, "line numbers on")
        b.js("history.back()")
        b.find(".ed .ln", 10)
        time.sleep(0.4)
        check(b.js("return getComputedStyle(document.querySelector('.ed > .ln'), '::after').content") == "counter(ln)", "each line gets its number")
        check(abs(b.js(left) - before) < 1, "the text stays where it was: the numbers go in the margin")
        # A table's hidden delimiter row and a code block's folded fences
        # still count: the line after them has its own number.
        b.click_el(b.find(".ed > .ln:last-child", 5))
        b.chord(KEYS["ctrl"], KEYS["end"])
        b.js("""const dt = new DataTransfer();
            dt.setData('text/plain', '\\n| a | b |\\n| --- | --- |\\n| 1 | 2 |\\n\\n```py\\nx = 1\\n```\\nend');
            document.querySelector('.ed').dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));""")
        time.sleep(0.4)
        b.click_el(b.find(".ed > .ln:first-child", 5))
        time.sleep(0.4)
        b.shot("line-numbers")
        n = b.js("""const lines = [...document.querySelectorAll('.ed > .ln')];
            let n = 0;
            for (const l of lines) {
                const cs = getComputedStyle(l);
                if (cs.display == 'none') continue;
                const inc = cs.counterIncrement.match(/\\bln (\\d+)/);
                n += inc ? +inc[1] : 0;
            }
            return [n, lines.length];""")
        check(n[0] == n[1], f"every line of the Markdown counts once ({n})")
        b.chord(KEYS["ctrl"], KEYS["end"])
        b.keys(KEYS["enter"] + "last")
        time.sleep(0.4)
        # Typing goes on as before: the numbers aren't text.
        b.click_el(b.find(".ed > .ln:last-child", 5))
        b.chord(KEYS["ctrl"], KEYS["end"])
        b.keys(" line")
        time.sleep(0.6)
        check(editor_text(b).endswith("last line"), f"typing is unaffected ({editor_text(b)!r})")
        # Relative: counted from the caret's line, which keeps its own.
        b.js("history.pushState(null, '', '/settings/editor'); dispatchEvent(new PopStateEvent('popstate'));")
        b.find(".relative-numbers-toggle", 10)
        b.js("document.querySelector('.relative-numbers-toggle').scrollIntoView({block: 'center'})")
        b.click_el(b.find(".relative-numbers-toggle", 10))
        b.wait("return document.documentElement.classList.contains('relative-numbers')", 5, "relative numbers on")
        b.js("history.back()")
        b.click_el(b.find(".ed > .ln:nth-child(4)", 10))
        time.sleep(0.4)
        shown = b.js("""const ed = document.querySelector('.ed');
            return [ed.style.getPropertyValue('--ln-cur'),
                    [...ed.children].map(l => getComputedStyle(l, '::after').content)];""")
        check(shown[0] == "4", f"the editor says the caret is on line 4 ({shown[0]})")
        check(shown[1][:5] == ["counter(up)"] * 3 + ["counter(ln)", "counter(down)"],
              f"above the caret's line counted down to it, below it counted on ({shown[1][:5]})")
        b.shot("relative-numbers")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_bullets(env):
    b = Browser(1000, 800)
    try:
        signup(b, uniq("bul"))
        new_note(b, "Nested", "")
        b.js("""const dt = new DataTransfer();
            dt.setData('text/plain', '- one\\n  - two\\n    - three\\n      - four\\n\\n  - after a blank line\\n- back out\\n\\ttabbed\\n- [ ] a task\\n1. numbered\\n   - under it');
            document.querySelector('.ed').dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));""")
        time.sleep(0.4)
        b.click_el(b.find(".note-title", 5))
        time.sleep(0.4)
        # Each bullet's look (what draws it); null where a line has none.
        looks = b.js("""return [...document.querySelectorAll('.ed > .ln')].map(l => {
            const bl = l.querySelector('.bl');
            return bl ? getComputedStyle(bl, '::before').backgroundImage : null;
        });""")
        dot, ring, square = looks[:3]
        check(len({dot, ring, square}) == 3 and looks[3] == square, "nested bullets: a dot, a ring, then a square further in")
        check(looks[5:7] == [ring, dot], "a blank line keeps the list's levels")
        check(looks[-1] == ring, "a bullet under a numbered item is one level in")
        b.shot("bullets")
        b.chord(KEYS["ctrl"], "e")
        b.find(".reading ul", 10)
        b.shot("bullets-reading")
        kinds = b.js("return [...document.querySelectorAll('.reading ul ul li, .reading > ul > li')].map(l => getComputedStyle(l).listStyleType)")
        check({"disc", "circle", "square"} <= set(kinds), f"the reading view's bullets take turns too ({kinds})")
        b.chord(KEYS["ctrl"], "e")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


# Viewport coordinates of the start and end of `text` in the editor.
TEXT_ENDS = """
const w = document.createTreeWalker(document.querySelector('.ed'), NodeFilter.SHOW_TEXT);
let n;
while ((n = w.nextNode())) {
  const i = n.data.indexOf(arguments[0]);
  if (i >= 0) {
    const r = document.createRange();
    r.setStart(n, i); r.setEnd(n, i + arguments[0].length);
    const rs = r.getClientRects(), a = rs[0], b = rs[rs.length - 1];
    return [a.left + 1, a.top + a.height / 2, b.right - 1, b.top + b.height / 2];
  }
}
return null;
"""


def test_editor_mouse(env):
    b = Browser()
    try:
        signup(b, uniq("ems"))
        new_note(b, "Mouse", "- first item" + KEYS["enter"] + "second item" + KEYS["enter"] + KEYS["enter"] + "plain text")
        time.sleep(0.5)
        check(editor_text(b) == "- first item\n- second item\n\nplain text", "typed a list and a paragraph")
        # The caret is in the paragraph; the list's markers are hidden. A drag
        # over an item selects it, although pressing the mouse there would
        # show the item's marker and move its text.
        x1, y1, x2, y2 = b.js(TEXT_ENDS, "second item")
        wd.req("POST", b.p("/actions"), {"actions": [{"type": "pointer", "id": "mouse", "parameters": {"pointerType": "mouse"},
            "actions": [{"type": "pointerMove", "origin": "viewport", "x": int(x1), "y": int(y1)},
                        {"type": "pointerDown", "button": 0}, {"type": "pause", "duration": 100},
                        {"type": "pointerMove", "origin": "viewport", "x": int(x2), "y": int(y2), "duration": 400},
                        {"type": "pointerUp", "button": 0}]}]})
        time.sleep(0.5)
        check(b.js("return getSelection().toString()") == "second item", f"a drag selects the text it goes over ({b.js('return getSelection().toString()')!r})")
        check(b.js("return document.querySelectorAll('.ed .ln')[1].classList.contains('active')"), "after the drag the line shows its markers")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_editor_safety(env):
    b = Browser()
    try:
        signup(b, uniq("sam"))
        new_note(b, "Links", "[evil](javascript:window.__pwned=1) [ok](https://example.org/)")
        # Links in the live editor: only web and e-mail links may be opened.
        b.js("window.__opened = []; window.open = (u) => { window.__opened.push(String(u)); return null; };")
        click = "document.querySelector(`.ed [data-link=\"${arguments[0]}\"]`).dispatchEvent(new MouseEvent('mousedown', {bubbles: true, cancelable: true, ctrlKey: true}));"
        b.js(click, 0)
        b.find_text(".toast", "Only web and e-mail links", 5)
        b.js(click, 1)
        time.sleep(0.3)
        check(b.js("return window.__opened") == ["https://example.org/"] and not b.js("return !!window.__pwned"),
              "the editor opens web links but not javascript: links")
        # A paste larger than the server accepts in one change is refused; syncing goes on.
        end = "const ed=document.querySelector('.ed'); ed.focus(); const s=getSelection(); s.selectAllChildren(ed); s.collapseToEnd();"
        b.js(end)
        b.js("const dt = new DataTransfer(); dt.setData('text/plain', 'x'.repeat(2200000)); document.querySelector('.ed').dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));")
        b.find_text(".toast", "too large to add at once", 15)
        check(len(editor_text(b)) < 1000, "a paste over the server's update limit is refused")
        b.js(end)
        b.keys(" after")
        b.wait("return (document.querySelector('.sync .lbl')||{}).textContent == 'Synced'", 20, "synced")
        path = b.js("return location.pathname")
        b.go(env.url.rstrip("/") + path)
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('after')", 20, "edit after the refused paste")
        check(True, "later edits still sync")
        # A file still uploading when you switch notes is not linked into the other note.
        new_note(b, "Other", "other body")
        b.click_el(b.find_text(".tree-item", "Links", 10))
        b.wait("return document.querySelector('.ed') && document.querySelector('.ed').textContent.includes('after')", 10, "back in Links")
        b.js("""
            const f = window.fetch;
            window.fetch = (r, o) => String(r.url || r).includes('/attachments/')
                ? new Promise(res => setTimeout(res, 2000)).then(() => f(r, o)) : f(r, o);
            const dt = new DataTransfer();
            dt.items.add(new File(['slow'], 'late.txt', {type: 'text/plain'}));
            document.querySelector('.ed').dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));
        """)
        b.click_el(b.find_text(".tree-item", "Other", 10))
        b.find_text(".toast", "The note was closed meanwhile", 15)
        check("late.txt" not in editor_text(b) and "other body" in editor_text(b), "a finished upload is not linked into the note opened meanwhile")
        # A native browser edit (reconciled from the DOM) keeps the note's no-break spaces.
        b.js(end)
        b.js("const dt = new DataTransfer(); dt.setData('text/plain', ' 10\\u00a0km'); document.querySelector('.ed').dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));")
        b.wait("return document.querySelector('.ed').textContent.includes('10\\u00a0km')", 5, "no-break space pasted")
        b.js("""
            const ed = document.querySelector('.ed');
            const n = document.createTreeWalker(ed.firstElementChild, NodeFilter.SHOW_TEXT).nextNode();
            n.data = 'X\\u00a0' + n.data;
            ed.dispatchEvent(new InputEvent('input', {bubbles: true, inputType: 'insertText', data: 'X'}));
        """)
        time.sleep(0.5)
        t = editor_text(b)
        check(t.startswith("X other") and "10 km" in t, "native edits keep existing no-break spaces and plain-space new ones")
        # Nodes the browser adds to the editor itself become lines of ours.
        b.js("""
            const ed = document.querySelector('.ed');
            const d = document.createElement('div'); d.innerHTML = '<span style="color:red">stray</span>'; ed.appendChild(d);
            ed.appendChild(document.createTextNode('loose'));
            ed.dispatchEvent(new InputEvent('input', {bubbles: true, inputType: 'insertText'}));
        """)
        time.sleep(0.5)
        check(editor_text(b).endswith("\nstray\nloose")
              and b.js("return Array.from(document.querySelector('.ed').childNodes).every(n => n.nodeType === 1 && n.classList.contains('ln') && !n.querySelector('[style]'))"),
              "after native edits the editor holds only its own lines")
        # Ticking a task in reading view changes its own box, not a later "[ ]".
        new_note(b, "Tasks", "")
        b.js("const dt = new DataTransfer(); dt.setData('text/plain', '- [x] buy [ ] boxes\\n> - [ ] quoted [x]'); document.querySelector('.ed').dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));")
        b.click(".seg button[title^='Reading']")
        b.find(".reading input.task", 10)
        b.js("document.querySelectorAll('.reading input.task')[0].click()")
        time.sleep(0.4)
        b.js("document.querySelectorAll('.reading input.task')[1].click()")
        time.sleep(0.4)
        b.click(".seg button[title='Live preview']")
        time.sleep(0.4)
        check(editor_text(b) == "- [ ] buy [ ] boxes\n> - [x] quoted [x]", "reading view toggles the task's own box")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_dates(env):
    b = Browser()
    day = """const d = new Date(); d.setDate(d.getDate() + arguments[0]);
             return d.getFullYear() + '-' + String(d.getMonth() + 1).padStart(2, '0') + '-' + String(d.getDate()).padStart(2, '0')"""
    try:
        signup(b, uniq("dora"))
        new_note(b, "Plans", "Dentist ")
        # @ offers days; Enter puts the date.
        b.keys("@to")
        b.find(".ed-menu button", 5)
        offered = b.js("return Array.from(document.querySelectorAll('.ed-menu button')).map(e => e.firstChild.textContent)")
        check(offered == ["Today", "Tomorrow"], f"@to offers today and tomorrow: {offered}")
        b.keys(KEYS["enter"])
        # A finished word becomes the date too.
        b.keys("and gym @yesterday.")
        today, yesterday = b.js(day, 0), b.js(day, -1)
        text = editor_text(b)
        check(f"Dentist @{today} and gym @{yesterday}." in text, f"the note holds the dates: {text!r}")
        # Away from the caret, they read as days.
        b.keys(KEYS["enter"] + "next")
        time.sleep(0.4)
        shown = b.js("return Array.from(document.querySelectorAll('.ed .dw')).filter(w => getComputedStyle(w).display !== 'none').map(w => w.textContent)")
        check(shown == ["Today", "Yesterday"], f"the editor shows Today and Yesterday: {shown}")
        b.click(".seg button[aria-label='Reading view']")
        b.find(".reading time.date", 5)
        read = b.js("return Array.from(document.querySelectorAll('.reading time.date')).map(t => [t.textContent, t.getAttribute('datetime')])")
        check(read == [["Today", today], ["Yesterday", yesterday]], f"so does the reading view: {read}")
        b.click(".seg button[aria-label='Live preview']")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_html(env):
    b = Browser()
    try:
        signup(b, uniq("hta"))
        new_note(b, "Html", "")
        body = ("<details>\n<summary>More</summary>\n\nHidden **bold**\n\n</details>\n\n"
                "Press <kbd>Ctrl</kbd>+<kbd>K</kbd>\n\n"
                "<div align=\"center\" style=\"position:fixed;inset:0;background:red\" class=\"modal-back\" onclick=\"window.__pwned=1\">\n"
                "<b>centered</b> <a href=\"javascript:window.__pwned=2\">bad</a> <a href=\"https://example.org/\">ok</a>\n</div>\n\n"
                "<script>window.__pwned = 3</script>\n\n<img src=x onerror=\"window.__pwned = 4\">\n\n"
                "<iframe src=\"https://example.org\"></iframe><form><input name=pw></form>\n\nend")
        b.js("const dt = new DataTransfer(); dt.setData('text/plain', arguments[0]); document.querySelector('.ed').dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));", body)
        time.sleep(0.6)
        check(editor_text(b) == body, "the editor keeps HTML as its source")
        # Live preview: away from the caret an HTML block shows only its preview.
        b.chord(KEYS["ctrl"], KEYS["end"])
        time.sleep(0.4)
        check(b.js("return !!document.querySelector('.ed .ln.html .hw div[align] b')"), "an HTML block shows its preview in the editor")
        check(b.js("return getComputedStyle(document.querySelector('.ed .hw')).display") != "none", "the preview shows away from the caret")
        source_folded = """return Array.from(document.querySelectorAll('.ed .ln.html')).every(l =>
            Array.from(l.childNodes).filter(n => !(n.dataset && 'w' in n.dataset)).every(n => {
                const r = document.createRange(); r.selectNodeContents(n); return r.getBoundingClientRect().height === 0; }))"""
        check(b.js(source_folded), "its source folds away")
        check(b.js("return Array.from(document.querySelectorAll('.ed .kbd')).map(k => k.textContent).join('+')") == "Ctrl+K", "inline HTML shows its look in the editor")
        check(b.js("return Array.from(document.querySelectorAll('.ed .mk.ht')).every(t => getComputedStyle(t).display === 'none')"), "and its tags hide away from the caret")
        check(not b.js("return !!document.querySelector('.ed .hw [style], .ed .hw [onclick], .ed .hw [class=modal-back], .ed .hw script, .ed .hw iframe, .ed .hw input')"),
              "the preview drops what isn't allowed")
        b.shot("html-editing")
        # A click on the preview shows the source; leaving the block shows the preview again.
        b.click(".ed .hw div[align] b")
        time.sleep(0.4)
        check(b.js("const l = document.querySelector('.ed .ln.html.active'); return !!l && l.textContent.startsWith('<div align')"), "a click on the preview shows the source")
        check(b.js("return getComputedStyle(document.querySelector('.ed .ln.active .hw')).display") == "none", "without the preview")
        check(not b.js(source_folded), "the source shows")
        b.shot("html-source")
        b.chord(KEYS["ctrl"], KEYS["end"])
        time.sleep(0.4)
        check(b.js(source_folded), "away from it, the preview again")
        check(editor_text(b) == body, "clicking changed nothing")
        # The reading view.
        b.click(".seg button[title^='Reading']")
        b.find(".reading details", 10)
        check(b.js("return document.querySelector('.reading details summary').textContent") == "More", "details and summary render")
        check(b.js("return document.querySelector('.reading details strong').textContent") == "bold", "Markdown inside HTML renders")
        check(b.js("return Array.from(document.querySelectorAll('.reading kbd')).map(k => k.textContent).join('+')") == "Ctrl+K", "inline HTML renders")
        check(b.js("return getComputedStyle(document.querySelector('.reading div[align]')).textAlign").endswith("center"), "align is kept")
        check(not b.js("return !!document.querySelector('.reading [style], .reading [onclick], .reading .modal-back, .reading script, .reading iframe, .reading form, .reading input:not(.task), .reading img[src]')"),
              "scripts, frames, forms, styles and event handlers are dropped")
        check(not b.js("return !!document.querySelector('.reading a[href^=\"javascript\"]')"), "javascript: links are dropped")
        check(b.js("return document.querySelector('.reading a[href=\"https://example.org/\"]').rel").startswith("noopener"), "web links open on their own")
        b.js("document.querySelector('.reading div[align] b').click()")
        time.sleep(0.3)
        check(not b.js("return !!window.__pwned"), "nothing in the note ran")
        b.shot("html-reading")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_callouts(env):
    b = Browser()
    paste = "const dt = new DataTransfer(); dt.setData('text/plain', arguments[0]); document.querySelector('.ed').dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));"
    def pick(title):
        b.click(".tb[title='Callout']")
        b.click(f".menu.callouts button[title='{title} callout']")
        time.sleep(0.4)
    # A box's height, and where a text in it starts: its lines in the editor, its element in the reading view.
    measure = """const [lines, text] = arguments;
        const ls = Array.from(document.querySelectorAll(lines)), box = ls[0].getBoundingClientRect();
        const w = document.createTreeWalker(ls[0].closest('.ed, .reading'), NodeFilter.SHOW_TEXT);
        let n; while ((n = w.nextNode()) && !(n.data.includes(text) && ls.some(l => l.contains(n))));
        const r = document.createRange(); r.setStart(n, n.data.indexOf(text)); r.setEnd(n, n.data.indexOf(text) + 1);
        const t = r.getBoundingClientRect();
        return [ls[ls.length - 1].getBoundingClientRect().bottom - box.top, t.left - box.left, t.top - box.top];"""
    def same_box(editor, reading, height=True):
        return all(abs(x - y) <= 1.5 for x, y in list(zip(editor, reading))[0 if height else 1:])
    try:
        signup(b, uniq("cal"))
        new_note(b, "Callouts", "")
        body = ("Intro\n\n> [!WARNING] Mind **the** gap\n> Text in it,\nand a lazy line.\n\n"
                "> [!tip]\n> No title of its own.\n\n> [!faq]- Folded?\n> Hidden at first.\n\n"
                "> [!note]\n> > [!bug] Nested\n> > inside\n>\n> outer again\n\n> plain quote\n\nend")
        b.js(paste, body)
        time.sleep(0.6)
        check(editor_text(b) == body, "the editor keeps callouts as their Markdown")
        b.chord(KEYS["ctrl"], KEYS["end"])
        time.sleep(0.4)
        # Live preview: every line of one is a line of its box.
        check(b.js("return document.querySelectorAll('.ed .ln.callout-warning').length") == 3, "a callout's lines, the lazy one too, are its box")
        check(b.js("const l = document.querySelector('.ed .ln.callout-warning.cot'); return Array.from(l.querySelectorAll('.mk')).every(m => getComputedStyle(m).display === 'none')"), "its type hides away from the caret")
        check(b.js("return document.querySelector('.ed .ln.callout-warning.cot .b').textContent") == "the", "its title is Markdown")
        check(b.js("return document.querySelector('.ed .ln.callout-tip.cot .cot-d').textContent") == "Tip", "without a title, the type is its title")
        check(b.js("const l = document.querySelector('.ed .ln.callout-warning'); return getComputedStyle(l).backgroundColor != getComputedStyle(document.querySelector('.ed')).backgroundColor"), "in a box of its color")
        check(b.js("return getComputedStyle(document.querySelector('.ed .ln.callout-warning.cot'), '::before').maskImage.includes('svg')"), "with its icon")
        check(b.js("return document.querySelectorAll('.ed .ln.callout-bug.nest.in-note').length") == 2, "a callout in a callout")
        check(b.js("return !!document.querySelector('.ed .ln.callout-note.cob') && document.querySelector('.ed .ln.callout-note.cob').textContent == '> outer again'"), "the outer one goes on after it")
        check(b.js("return document.querySelectorAll('.ed .ln.quote:not(.callout)').length") == 1, "a plain quote stays a quote")
        editor_box = b.js(measure, ".ed .ln.callout-tip", "No title")
        editor_nested = b.js(measure, ".ed .ln.callout-note, .ed .ln.in-note", "inside")
        b.shot("callouts-editing")
        # The toolbar: a new one on an empty line, then another type for it.
        b.keys(KEYS["enter"] + KEYS["enter"])
        pick("Success")
        b.keys("Done")
        check(editor_text(b).endswith("end\n\n> [!success]\n> Done"), "the toolbar starts a callout, the caret in its text")
        check(b.js("return document.querySelector('.ed .ln.callout-success.cot .cot-d').textContent") == "Success", "shown with its type as its title")
        pick("Danger")
        check(editor_text(b).endswith("end\n\n> [!danger]\n> Done"), "and changes the type of the one the caret is in")
        b.keys(KEYS["enter"] + "more")
        check(editor_text(b).endswith("> [!danger]\n> Done\n> more"), "Enter continues it")
        # The reading view.
        b.click(".seg button[title^='Reading']")
        b.find(".reading .callout", 10)
        # (Its text also says where it is in the note, for comments: compare
        # what is shown.)
        title = b.js("const t = document.querySelector('.reading .callout-warning .co-name');"
                     "return [t.textContent, Array.from(t.querySelectorAll('strong')).map(s => s.textContent)]")
        check(title == ["Mind the gap", ["the"]], "the reading view shows the title")
        check(b.js("return document.querySelector('.reading .callout-warning .co-body').textContent.trim()") == "Text in it,\nand a lazy line.", "and the text")
        check(b.js("return document.querySelector('.reading .callout-tip .co-name').textContent") == "Tip", "or the type as the title")
        check(b.js("const i = document.querySelector('.reading .callout-tip .co-icon').getBoundingClientRect(); return i.width > 8 && i.height > 8"), "with an icon")
        reading_box = b.js(measure, ".reading .callout-tip", "No title")
        check(same_box(editor_box, reading_box), f"a callout's box looks the same in the editor and the reading view ({editor_box} / {reading_box})")
        # In the outer one (its height differs: a `>` line in the editor is a line).
        reading_nested = b.js(measure, ".reading .callout-note", "inside")
        check(same_box(editor_nested, reading_nested, height=False), f"a nested one sits where it does in the reading view ({editor_nested} / {reading_nested})")
        check(not b.js("return document.querySelector('.reading details.callout-question').open"), "a callout with - starts folded")
        check(not b.js("return document.querySelector('.reading .callout-question .co-body').checkVisibility()"), "its text hidden")
        b.click(".reading .callout-question summary")
        time.sleep(0.3)
        check(b.js("return document.querySelector('.reading details.callout-question').open"), "and opens with a click")
        check(b.js("return !!document.querySelector('.reading .callout-note .co-body > .callout-bug')"), "nested callouts nest")
        check(b.js("return document.querySelectorAll('.reading blockquote').length") == 1, "a plain quote stays a quote")
        check(not b.js("return document.querySelector('.reading').textContent.includes('[!')"), "no type markers show")
        b.shot("callouts-reading")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_math(env):
    b = Browser()
    paste = "const dt = new DataTransfer(); dt.setData('text/plain', arguments[0]); document.querySelector('.ed').dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));"
    # Whether the text (not the widgets) of the lines matching a selector takes no room.
    folded = """return Array.from(document.querySelectorAll(arguments[0])).every(l =>
        Array.from(l.childNodes).filter(n => !(n.dataset && 'w' in n.dataset)).every(n => {
            const r = document.createRange(); r.selectNodeContents(n); return r.getBoundingClientRect().height === 0; }))"""
    try:
        signup(b, uniq("mth"))
        new_note(b, "Math", "")
        body = ("Euler: $e^{i\\pi} + 1 = 0$, prices $5 and $10.\n\n\\$x$ is money.\n\n"
                "$$\n\\frac{a}{b} = \\sqrt{x^2}\n$$\n\n"
                "Water: $\\ce{2H2 + O2 -> 2H2O}$ and $\\frac{1}$\n\nend")
        b.js(paste, body)
        time.sleep(0.6)
        check(editor_text(b) == body, "the editor keeps math as its LaTeX")
        b.chord(KEYS["ctrl"], KEYS["end"])
        time.sleep(0.4)
        # Inline: typeset away from the caret's line, one per formula.
        first = ".ed .ln:first-child"
        check(b.js("return document.querySelectorAll(arguments[0] + ' .w.mw math').length", first) == 1, "a formula in a line is typeset, the prices aren't")
        check(b.js("return getComputedStyle(document.querySelector(arguments[0] + ' .w.mw')).display", first) == "inline", "away from the caret")
        check(b.js("return Array.from(document.querySelectorAll(arguments[0] + ' .mth')).every(m => getComputedStyle(m).display === 'none')", first), "its LaTeX hidden")
        # A block of display math folds to its formula.
        check(b.js("return !!document.querySelector('.ed .ln.math.mc .w.mb math[display=block] mfrac')"), "a block of math shows its formula on its last line")
        check(b.js(folded, ".ed .ln.math"), "its source folds away")
        # Chemistry, and a formula that can't be typeset.
        water = b.js("return Array.from(document.querySelectorAll('.ed .ln')).find(l => l.textContent.startsWith('Water'))"
                     ".querySelectorAll('.w.mw').length")
        check(water == 2, "chemistry and a broken formula each get a widget")
        check(b.js("return !!document.querySelector('.ed .w.mw math') && !document.querySelector('.ed .w.mw').textContent.includes('\\\\ce')"), "chemistry is typeset")
        check(b.js("return document.querySelector('.ed .w.mw .merr').textContent") == "$\\frac{1}$", "a broken formula shows its source")
        check(bool(b.js("return document.querySelector('.ed .w.mw .merr').title")), "saying why")
        b.shot("math-editing")
        # A click on a block's formula: its source, the formula still under it.
        b.click(".ed .w.mb math")
        time.sleep(0.4)
        check(b.js("return document.querySelectorAll('.ed .ln.math.active').length") == 3, "a click on a formula shows its source")
        check(not b.js(folded, ".ed .ln.math"), "the source shows")
        check(b.js("return getComputedStyle(document.querySelector('.ed .ln.math.active .w.mb')).display") != "none", "and the formula stays under it")
        b.keys(KEYS["end"] + " + 1")
        time.sleep(0.4)
        check("\\sqrt{x^2} + 1\n$$" in editor_text(b), "typing goes into the formula")
        check(b.js("return document.querySelector('.ed .w.mb math').textContent.includes('1')"), "which is typeset again as it changes")
        b.chord(KEYS["ctrl"], KEYS["end"])
        time.sleep(0.4)
        check(b.js(folded, ".ed .ln.math"), "away from it, folded again")
        # The reading view.
        b.click(".seg button[title^='Reading']")
        b.find(".reading math", 10)
        maths = b.js("return Array.from(document.querySelectorAll('.reading math')).map(m => m.textContent)")
        check(len(maths) == 3, f"the reading view typesets the same formulas ({maths})")
        check(b.js("return !!document.querySelector('.reading .mathblock math[display=block]')"), "a block as a block")
        text = b.js("return document.querySelector('.reading').textContent")
        check("prices $5 and $10." in text and "$x$ is money." in text, "prices and escaped dollars stay text")
        check(b.js("return !!document.querySelector('.reading .merr')"), "a broken formula shows as one")
        b.shot("math-reading")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_diagrams(env):
    b = Browser()
    paste = "const dt = new DataTransfer(); dt.setData('text/plain', arguments[0]); document.querySelector('.ed').dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));"
    loaded = "return performance.getEntriesByType('resource').some(e => e.name.includes('notekpr_diagram_bg.wasm'))"
    folded = """return Array.from(document.querySelectorAll('.ed .ln.code.mmd')).every(l => l.getBoundingClientRect().height === 0)"""
    try:
        signup(b, uniq("dgm"))
        new_note(b, "Diagrams", "")
        check(not b.js(loaded), "what draws diagrams isn't loaded with the app")
        body = ("Intro\n\n```mermaid\nflowchart LR\n  A[Start] --> B{Shared?}\n  click B href \"https://example.org/\"\n  A --> L[Linked note]\n  class L internal-link\n```\n\n"
                "```mermaid\nflowchart LR\n  A -->\n```\n\n"
                "```mermaid\nflowchart LR\n  X[\"<div class='cover' style='position:fixed;inset:0;background:red'>fake</div>\"] --> Y\n```\n\nend")
        b.js(paste, body)
        b.chord(KEYS["ctrl"], KEYS["end"])
        b.find(".ed .w.dg svg", 30)
        check(b.js(loaded), "it loads when a note shows a diagram")
        check(editor_text(b) == body, "the editor keeps a diagram as its code")
        check("Start" in b.js("return document.querySelector('.ed .w.dg svg').textContent"), "the diagram is drawn")
        check(b.js(folded), "its code folds away")
        check(b.js("return !!document.querySelector('.ed .w.dg svg a[href=\"https://example.org/\"][target=_blank]')"), "its links open in a new tab")
        check(b.js("return !!document.querySelector('.ed .w.dg .dgerr')"), "one that can't be drawn says why")
        covers = """const c = document.querySelector('.ed .w.dg .cover'); if (!c) return 'gone';
            const r = c.getBoundingClientRect(), box = c.closest('.w.dg').getBoundingClientRect();
            const shown = (x, y) => document.elementFromPoint(x, y)?.closest('.cover') === c;
            return shown(5, 5) || shown(innerWidth - 5, innerHeight - 5) ? 'covers' : 'inside'"""
        check(b.js(covers) != "covers", "a diagram can't draw over the app")
        b.shot("diagrams-editing")
        # A click on it: its code, the diagram still under it, following edits.
        b.click(".ed .w.dg svg .node")
        time.sleep(0.4)
        check(b.js("return document.querySelectorAll('.ed .ln.mmd.active').length") >= 5, "a click on a diagram shows its code")
        check(not b.js(folded), "the code shows")
        check(b.js("return getComputedStyle(document.querySelector('.ed .ln.mmd.active .w.dg')).display") != "none", "the diagram stays under it")
        # At the end of the line `A[Start] --> B{Shared?}`, a line more.
        b.js("""const w = document.createTreeWalker(document.querySelector('.ed'), NodeFilter.SHOW_TEXT);
            let n, last; while ((n = w.nextNode())) if (n.data.includes('Shared?}')) last = n;
            getSelection().collapse(last, last.data.length);""")
        time.sleep(0.2)
        b.keys(KEYS["enter"] + "B --> C[Done]")
        time.sleep(0.6)
        check("C[Done]" in editor_text(b), "typing goes into its code")
        check("Done" in b.js("return document.querySelector('.ed .w.dg').textContent"), "and the diagram follows")
        b.chord(KEYS["ctrl"], KEYS["end"])
        time.sleep(0.4)
        check(b.js(folded), "away from it, folded again")
        # The reading view.
        b.click(".seg button[title^='Reading']")
        b.find(".reading .diagram svg", 10)
        check("Done" in b.js("return document.querySelector('.reading .diagram svg').textContent"), "the reading view shows the diagram")
        arrows = """const svg = document.querySelector('.reading .diagram svg');
            const path = svg.querySelector('[marker-end]'); const id = path.getAttribute('marker-end').slice(5, -1);
            return svg.contains(document.getElementById(id))"""
        check(b.js(arrows), "its arrows point at its own markers, not the editor's hidden copy")
        check(b.js("return !!document.querySelector('.reading .codeblock + .dgerr, .reading .dgerr')"), "and the code of one that can't be drawn, saying why")
        b.shot("diagrams-reading")
        # A box linked to a note, as in Obsidian (`class A internal-link`):
        # it opens the note its label names, made if there's none yet.
        title = "return document.querySelector('.note-title')?.value"
        check(b.js("return getComputedStyle(document.querySelector('.reading .diagram .node.internal-link')).cursor") == "pointer",
              "a box linked to a note shows it's a link")
        b.click(".reading .diagram .node.internal-link")
        b.wait(title + " === 'Linked note'", 10, "the note it names")
        b.js("history.back()")
        b.wait(title + " === 'Diagrams'", 10, "back")
        b.click(".seg button[title='Live preview']")
        b.find(".ed .w.dg svg .node.internal-link", 30)
        b.chord(KEYS["ctrl"], KEYS["end"])
        # Chromium scrolls to the end smoothly: a click while it moves misses
        # the box. Click once it stands still (in two looks in a row).
        b.wait("""const t = document.querySelector('.ed .w.dg svg .node.internal-link').getBoundingClientRect().top;
            const still = window.lastTop === t; window.lastTop = t; return still""", 10, "the scrolling to stop")
        b.click(".ed .w.dg svg .node.internal-link")
        b.wait(title + " === 'Linked note'", 10, "the editor's diagram opens it too")
        check(not severe_logs(b), "no browser errors")
    finally:
        b.close()


def test_colors(env):
    b, m = Browser(), Browser(390, 844)
    red, yellow = '<span style="color: #e44045">', '<span style="background-color: #ffd0004d">'
    def pick(br, title):
        br.click(".tb[title='Text and background color']")
        br.click(f".menu.colors button[title='{title}']")
        time.sleep(0.4)
    try:
        signup(b, uniq("co"))
        # Below the first lines: the comment button over a selection would cover the toolbar.
        new_note(b, "Colors", "Colors\n\n\nMake this word red and that one blue.")
        check(b.js(SELECT_TEXT, "word"), "the word is in the note")
        pick(b, "Red text")
        check(f"this {red}word</span> red" in editor_text(b), "the toolbar writes a color other editors show too")
        check(b.js("return Array.from(document.querySelectorAll('.ed .fg-red:not(.mk)')).map(e => e.textContent).join('')") == "word", "the editor shows it")
        check(b.js("const e = document.querySelector('.ed .fg-red:not(.mk)'); return getComputedStyle(e).color != getComputedStyle(e.closest('.ln')).color"), "in color")
        b.shot("colors-menu-closed")
        # The selection stays on the colored text: a background for it, then none.
        pick(b, "Yellow background")
        check(f"this {red}{yellow}word</span></span> red" in editor_text(b), "text and background colors are separate")
        pick(b, "No background")
        pick(b, "Default text color")
        check("Make this word red and that one blue." in editor_text(b), "and both come off again, leaving no tags")
        check(b.js(SELECT_TEXT, "blue"), "the other word is in the note")
        pick(b, "Blue text")
        # Colors other editors write.
        foreign = '\n\n<font color="#ff0000">legacy</font> and <mark style="background: #BBFABBA6;">marked</mark>'
        b.chord(KEYS["ctrl"], KEYS["end"])
        b.js("const dt = new DataTransfer(); dt.setData('text/plain', arguments[0]); document.querySelector('.ed').dispatchEvent(new ClipboardEvent('paste', {clipboardData: dt, bubbles: true, cancelable: true}));", foreign)
        time.sleep(0.6)
        check(b.js("return document.querySelector('.ed .bg-green:not(.mk)')?.textContent") == "marked", "a highlight colored in another editor shows its color")
        b.click(".seg button[title^='Reading']")
        b.find(".reading p", 10)
        check(b.js("return document.querySelector('.reading .fg-blue')?.textContent") == "blue", "the reading view shows colors")
        check(b.js("return document.querySelector('.reading font.fg-red')?.textContent") == "legacy", "<font color> too")
        check(b.js("const e = document.querySelector('.reading mark.bg-green'); return !!e && getComputedStyle(e).backgroundColor != getComputedStyle(document.querySelector('.reading')).backgroundColor"), "and colored highlights")
        check(not b.js("return !!document.querySelector('.reading [style]')"), "never with the note's own CSS")
        b.shot("colors-reading")
        check(not severe_logs(b), "no browser errors")
        # On a phone the menu isn't cut off by the scrolling toolbar.
        signup(m, uniq("cm"))
        m.click(".note-head .mobile-only")
        time.sleep(0.4)
        new_note(m, "Phone", "Colors\n\n\ntap here")
        check(m.js(SELECT_TEXT, "here"), "the word is in the note")
        m.click(".tb[title='Text and background color']")
        hit = m.js("const b = document.querySelector(\".menu.colors button[title='Pink background']\"); if (!b) return false; const r = b.getBoundingClientRect(); const e = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2); return !!e && b.contains(e);")
        m.shot("colors-phone")
        check(hit, "the color menu shows whole on a phone")
        m.click(".menu.colors button[title='Pink background']")
        time.sleep(0.4)
        check('<span style="background-color: #d6409f4d">here</span>' in editor_text(m), "and works there")
    finally:
        b.close()
        m.close()
