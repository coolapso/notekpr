"""Browser tests: comments and mentions. suite.py runs them (TESTS)."""
import time

from common import uniq, check, severe_logs, new_note, share, SELECT_TEXT
from wd import Browser, KEYS, signup


def test_comments(env):
    a, b = Browser(), Browser()
    def comment_on(br, text, body):
        check(br.js(SELECT_TEXT, text), f"“{text}” is in the note")
        br.click(".cm-offer", 5)
        br.wait("return !!document.activeElement && document.activeElement.matches('.cm-compose textarea')", 5, "the comment form")
        br.keys(body)
        br.chord(KEYS["ctrl"], KEYS["enter"])
        br.wait("return !document.querySelector('.cm-compose')", 5, "the comment is sent")
    def open_highlight(br, nth=0):
        """Click the middle of a comment's highlight."""
        r = br.js("const h = document.querySelectorAll('.ed-marks .hl.cm')[arguments[0]]; if (!h) return null; const b = h.getBoundingClientRect(); return [b.left + b.width / 2, b.top + b.height / 2];", nth)
        check(r is not None, "a highlight is there")
        br.js("const [x, y] = arguments; const el = document.elementFromPoint(x, y);"
              "const p = document.caretPositionFromPoint ? document.caretPositionFromPoint(x, y) : null;"
              "if (p) { const s = getSelection(); s.collapse(p.offsetNode, p.offset); }"
              "el.dispatchEvent(new MouseEvent('click', {bubbles: true, clientX: x, clientY: y}));", r[0], r[1])
        br.find(".cm-thread", 5)
    texts_expr = "Array.from(document.querySelectorAll('.cm-thread .cm-text')).map(e => e.textContent)"
    texts = "return " + texts_expr
    try:
        an, bn = uniq("cora"), uniq("cid")
        signup(a, an)
        signup(b, bn)
        new_note(a, "Groceries", "Buy milk and bread today")
        url = a.js("return location.pathname")
        share(a, ".sb-bottom button:nth-child(2)", bn, role="viewer", by=b)

        # The owner comments on some of the text: highlighted, thread open.
        comment_on(a, "milk", "Oat milk?")
        a.wait("return document.querySelectorAll('.ed-marks .hl.cm').length === 1", 5, "the highlight")
        a.find(".cm-thread", 5)
        check(a.js(texts) == ["Oat milk?"], "the text gets a highlight and the thread opens by it")
        check(a.js("return document.querySelector('.ed').textContent.includes('Buy milk and bread today')"),
              "the note's text is untouched")
        a.chord(KEYS["escape"])

        # A viewer sees it, opens it from the text and replies.
        b.go(env.url.rstrip("/") + url)
        b.wait("return document.querySelectorAll('.ed-marks .hl.cm').length === 1", 20, "the viewer's highlight")
        open_highlight(b)
        check(b.js(texts) == ["Oat milk?"] and not b.js("return !!document.querySelector('.cm-thread .cm-unverified')"),
              "a viewer opens the thread from its text (author verified)")
        b.js("document.querySelector('.cm-reply textarea').focus()")
        b.keys("Yes please")
        b.click(".cm-reply .btn.primary")
        b.wait("return document.querySelectorAll('.cm-thread .cm-item').length === 2", 5, "the reply")
        a.wait("return document.querySelector('.cm-count .badge') && document.querySelector('.cm-count .badge').textContent === '1'", 15, "the owner's count")
        open_highlight(a)
        a.wait("return " + texts_expr + ".length === 2", 15, "the reply reaches the owner")
        check(a.js(texts) == ["Oat milk?", "Yes please"], "the viewer's reply reaches the owner live")
        a.chord(KEYS["escape"])

        # The viewer comments too; the side panel lists both.
        comment_on(b, "bread", "Whole grain")
        a.wait("return document.querySelectorAll('.ed-marks .hl.cm').length === 2", 15, "the viewer's comment")
        a.click(".cm-count")
        a.wait("return document.querySelectorAll('.cm-section .cm-entry').length === 2", 5, "the list")
        check(True, "viewers comment too; the side panel lists the threads")

        # Resolved: the highlight goes, for everyone.
        open_highlight(a)
        a.click(".cm-thread .cm-head button[title='Resolve']")
        a.wait("return document.querySelectorAll('.ed-marks .hl.cm').length === 1", 5, "resolved")
        b.wait("return document.querySelectorAll('.ed-marks .hl.cm').length === 1", 15, "resolved for the viewer")
        check(True, "a resolved thread loses its highlight, for everyone")

        # The reading view: highlights there too; a click opens a thread, the
        # list opens one in place, and selected text is commented on.
        a.click(".seg button[aria-label='Reading view']")
        a.wait("return document.querySelectorAll('.reading .cmt').length === 1", 5, "the reading view's highlight")
        a.js("document.querySelector('.reading .cmt').click()")
        a.find(".cm-thread", 5)
        check(a.js(texts) == ["Whole grain"] and a.js("return !!document.querySelector('.reading .cmt.cmt-open')"),
              "the reading view highlights threads; a click opens one")
        a.chord(KEYS["escape"])
        check(a.js(SELECT_TEXT, "today", ".reading"), "“today” is in the reading view")
        a.click(".cm-offer", 5)
        a.wait("return !!document.activeElement && document.activeElement.matches('.cm-compose textarea')", 5, "the comment form")
        a.keys("Or tomorrow?")
        a.chord(KEYS["ctrl"], KEYS["enter"])
        a.wait("return document.querySelectorAll('.reading .cmt').length === 2", 5, "the new highlight")
        a.find(".cm-thread", 5)
        marked = a.js("return Array.from(document.querySelectorAll('.reading .cmt')).map(e => e.textContent)")
        check("today" in marked and a.js(texts) == ["Or tomorrow?"],
              "text selected in the reading view is commented on, and its thread opens there")
        b.wait("return document.querySelectorAll('.ed-marks .hl.cm').length === 2", 15, "the comment from the reading view reaches the viewer")
        a.chord(KEYS["escape"])
        a.click(".cm-count")
        a.wait("return document.querySelectorAll('.cm-section .cm-entry').length === 2", 5, "the list")
        a.js("document.querySelectorAll('.cm-section .cm-entry')[0].click()")
        a.find(".cm-thread", 5)
        check(a.js("return !document.querySelector('.reading').classList.contains('hidden')"),
              "the list opens a thread in the reading view (without switching to the editor)")
        a.chord(KEYS["escape"])
        a.click(".seg button[aria-label='Live preview']")

        # The owner turns comments by viewers off.
        a.click(".sb-label button[title='Vault settings']")
        a.find(".modal .viewers-comment input", 5)
        a.js("document.querySelector('.modal .viewers-comment input').click()")
        time.sleep(0.8)
        a.chord(KEYS["escape"])
        b.go(env.url.rstrip("/") + url)
        b.wait("return document.querySelectorAll('.ed-marks .hl.cm').length === 2", 20, "reloaded")
        b.js(SELECT_TEXT, "today")
        time.sleep(0.6)
        check(not b.js("return !!document.querySelector('.cm-offer')"), "once the owner turns it off, viewers can't comment")
        check(not severe_logs(a, b), "no browser errors")
    finally:
        a.close()
        b.close()


def test_mentions(env):
    a, b = Browser(), Browser()
    texts = "return Array.from(document.querySelectorAll('.cm-thread .cm-text')).map(e => e.textContent)"
    badge = "return (document.querySelector('.sb-mentions .badge') || {}).textContent || ''"
    try:
        an, bn = uniq("mia"), uniq("max")
        signup(a, an)
        signup(b, bn)
        new_note(a, "Fence", "Paint the fence green")
        url = a.js("return location.pathname")
        share(a, ".sb-bottom button:nth-child(2)", bn, by=b)

        # Typing @ offers the vault's members; picking one mentions them.
        check(a.js(SELECT_TEXT, "fence"), "“fence” is in the note")
        a.click(".cm-offer", 5)
        a.wait("return !!document.activeElement && document.activeElement.matches('.cm-compose textarea')", 5, "the comment form")
        a.keys("Ask @" + bn[:3])
        a.find(".mention-menu button", 5)
        offered = a.js("return Array.from(document.querySelectorAll('.mention-menu button > span:not(.avatar)')).map(e => e.textContent)")
        check(offered == [bn.capitalize()], f"@ offers the vault's members, not oneself: {offered}")
        a.keys(KEYS["enter"])
        a.keys("about the color")
        a.chord(KEYS["ctrl"], KEYS["enter"])
        a.wait("return !document.querySelector('.cm-compose')", 5, "the comment is sent")
        a.find(".cm-thread", 5)
        check(a.js(texts) == [f"Ask @{bn.capitalize()} about the color"]
              and a.js("return document.querySelector('.cm-thread .mention').textContent") == "@" + bn.capitalize(),
              "the mention is marked in the comment")
        a.chord(KEYS["escape"])

        # The member sees it in the sidebar's mentions, and opens its thread.
        b.wait(badge + " === '1'", 20, "the member's unread mention")
        b.click(".sb-mentions button.icon-btn")
        b.find(".mentions-menu .mention-item.unread", 5)
        item = b.js("return document.querySelector('.mentions-menu .mention-item').textContent")
        check(an.capitalize() in item and "Fence" in item, f"the inbox says who mentioned them, where: {item}")
        b.click(".mentions-menu .mention-item")
        b.wait("return location.pathname === arguments[0]", 10, "the note opens", url)
        b.find(".cm-thread", 10)
        check(b.js(texts) == [f"Ask @{bn.capitalize()} about the color"]
              and b.js("return document.querySelector('.cm-thread .mention.me') !== null"),
              "a mention opens its thread, the mention marked as theirs")
        b.wait(badge + " === ''", 10, "read")
        check(True, "an opened mention is read")

        # Mentioned again while elsewhere: announced as it arrives.
        b.go(env.url)
        b.find(".sb-mentions", 20)
        time.sleep(1.5)
        a.js("document.querySelector('.cm-count').click()")
        a.wait("return document.querySelectorAll('.cm-section .cm-entry').length === 1", 5, "the list")
        a.js("document.querySelector('.cm-section .cm-entry').click()")
        a.find(".cm-thread .cm-reply textarea", 5)
        a.js("document.querySelector('.cm-reply textarea').focus()")
        a.keys("Thanks @" + bn[:2])
        a.find(".mention-menu button", 5)
        a.keys(KEYS["tab"])
        a.click(".cm-reply .btn.primary")
        a.wait("return document.querySelectorAll('.cm-thread .cm-item').length === 2", 5, "the reply")
        b.wait(badge + " === '1'", 20, "the new mention")
        b.wait("return Array.from(document.querySelectorAll('.toast')).some(t => t.textContent.includes('mentioned you'))", 10, "the toast")
        check(True, "a new mention is announced live")
        b.click(".sb-mentions button.icon-btn")
        b.click_el(b.find_text(".mentions-head button", "Mark all as read", 5))
        b.wait(badge + " === ''", 5, "all read")
        check(True, "all mentions can be marked read at once")
        check(not severe_logs(a, b), "no browser errors")
    finally:
        a.close()
        b.close()
