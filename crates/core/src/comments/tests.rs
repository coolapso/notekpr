use super::*;

const V: &str = "vault";
const N: &str = "note";

fn record(author: &str, action: Action) -> Record {
    Record::new(author, 1, action)
}

fn comment(author: &str, body: &str) -> Record {
    record(
        author,
        Action::Comment {
            body: body.into(),
            anchor: Anchor {
                start: vec![1],
                end: vec![2],
                quote: "text".into(),
            },
        },
    )
}

fn reply(author: &str, thread: &Record, body: &str) -> Record {
    record(
        author,
        Action::Reply {
            thread: thread.id.clone(),
            body: body.into(),
        },
    )
}

struct People {
    keys: HashMap<String, AccountSecret>,
}

impl People {
    fn new() -> Self {
        People {
            keys: ["alice", "bob", "owner"]
                .into_iter()
                .map(|n| (n.to_string(), AccountSecret::generate()))
                .collect(),
        }
    }

    fn sign(&self, r: &Record) -> Signed {
        Signed::sign(&self.keys[&r.author], V, N, r).unwrap()
    }

    fn log(&self, records: &[&Record]) -> CommentLog {
        let mut log = CommentLog::default();
        for (i, r) in records.iter().enumerate() {
            log.insert(self.sign(r), Some(i as i64 + 1), 1).unwrap();
        }
        log
    }

    fn threads(&self, log: &CommentLog) -> Vec<Thread> {
        threads(
            log,
            |e| {
                let key = self.keys.get(&e.record.author)?.public();
                e.signed.verify(&key, V, N).then_some(Trust::Verified)
            },
            |u| u == "owner",
        )
    }
}

#[test]
fn records_of_kinds_from_newer_releases_are_kept_but_change_nothing() {
    let p = People::new();
    let c = comment("alice", "Nice");
    // As a newer release signs a kind of record this one doesn't know.
    let bytes = format!(
        r#"{{"id":"r9","author":"bob","created":2,"kind":"react","target":"{}","emoji":"👍","mentions":["alice"]}}"#,
        c.id
    )
    .into_bytes();
    let newer = Signed {
        signature: p.keys["bob"].sign(&statement(V, N, &bytes)).to_vec(),
        record: bytes,
    };
    assert_eq!(newer.decode().unwrap().action, Action::Other);
    let mut log = p.log(&[&c]);
    assert!(log.insert(newer.clone(), Some(2), 1).unwrap());
    assert_eq!(p.threads(&log), p.threads(&p.log(&[&c])));
    // The local copy keeps it as signed, for when the app knows it.
    let kept = CommentLog::from_bytes(&log.to_bytes()).unwrap();
    assert_eq!(kept.entries().len(), 2);
    assert_eq!(kept.entries()[1].signed, newer);
    // This release never signs one.
    assert!(Signed::sign(&p.keys["bob"], V, N, &record("bob", Action::Other)).is_err());
}

#[test]
fn signing_and_payloads() {
    let p = People::new();
    let r = comment("alice", "Nice");
    let s = p.sign(&r);
    let alice = p.keys["alice"].public();
    assert!(s.verify(&alice, V, N));
    assert_eq!(Signed::from_payload(&s.to_payload()).unwrap(), s);
    assert_eq!(s.decode().unwrap(), r);
    // Bound to the vault, the note and the author's key.
    assert!(!s.verify(&alice, V, "other"));
    assert!(!s.verify(&alice, "other", N));
    assert!(!s.verify(&p.keys["bob"].public(), V, N));
    let mut forged = s.clone();
    forged.record = serde_json::to_vec(&comment("alice", "Changed")).unwrap();
    assert!(!forged.verify(&alice, V, N));
    // Nothing malformed is signed or read.
    assert!(Signed::sign(&p.keys["alice"], V, N, &comment("alice", " ")).is_err());
    let mut long = comment("alice", &"x".repeat(MAX_BODY_CHARS + 1));
    assert!(long.check().is_err());
    long.action = Action::Delete {
        target: "../x".into(),
    };
    assert!(long.check().is_err());
    assert!(Signed::from_payload(b"not json").is_err());
}

#[test]
fn the_log_keeps_each_record_once() {
    let p = People::new();
    let a = comment("alice", "One");
    let b = reply("bob", &a, "Two");
    let mut log = CommentLog::default();
    // Sent, not stored yet.
    assert!(log.insert(p.sign(&b), None, 0).unwrap());
    assert!(log.insert(p.sign(&a), Some(5), 1).unwrap());
    assert_eq!(log.entries()[0].record, a);
    // Stored: it gets its place.
    let sb = log.entries()[1].signed.clone();
    assert!(log.insert(sb.clone(), Some(7), 1).unwrap());
    assert_eq!(log.entries()[1].seq, Some(7));
    // Again (encrypted anew when the note was shared): no change, but
    // it is under the newer key now too.
    let doc_epoch = crate::keys::FIRST_DOC_EPOCH;
    assert!(!log.insert(sb, Some(9), doc_epoch).unwrap());
    assert_eq!(
        (log.entries()[1].seq, log.entries()[1].epoch),
        (Some(7), doc_epoch)
    );
    // Another record under a known id: ignored.
    let mut other = comment("alice", "Other");
    other.id = a.id.clone();
    assert!(!log.insert(p.sign(&other), Some(10), 1).unwrap());
    assert_eq!(log.entries().len(), 2);
    assert_eq!(log.entries()[0].record, a);
    // Kept in a local copy and read back.
    let back = CommentLog::from_bytes(&log.to_bytes()).unwrap();
    assert_eq!(back.entries(), log.entries());
}

#[test]
fn folding_into_threads() {
    let p = People::new();
    let t = comment("alice", "Is this right?");
    let r1 = reply("bob", &t, "Yes");
    let r2 = reply("alice", &t, "Thanks");
    let edit = |by: &str, target: &Record, body: &str| {
        record(
            by,
            Action::Edit {
                target: target.id.clone(),
                body: body.into(),
            },
        )
    };
    let delete = |by: &str, target: &Record| {
        record(
            by,
            Action::Delete {
                target: target.id.clone(),
            },
        )
    };
    let resolve = record(
        "bob",
        Action::Resolve {
            thread: t.id.clone(),
        },
    );
    let e1 = edit("bob", &r1, "Yes, it is");
    let e2 = edit("alice", &r1, "No");
    let log = p.log(&[&t, &r1, &r2, &e1, &e2, &resolve]);
    let th = p.threads(&log);
    assert_eq!(th.len(), 1);
    assert_eq!(th[0].root.body, "Is this right?");
    let replies: Vec<_> = th[0]
        .replies
        .iter()
        .map(|c| (&*c.author, &*c.body, c.edited))
        .collect();
    // Only its author edits a reply.
    assert_eq!(
        replies,
        [("bob", "Yes, it is", true), ("alice", "Thanks", false)]
    );
    assert_eq!(th[0].resolved_by.as_deref(), Some("bob"));

    // Deleting: someone else's reply — no; one's own — yes; an owner — yes.
    let reopen = record(
        "alice",
        Action::Reopen {
            thread: t.id.clone(),
        },
    );
    let d1 = delete("alice", &r1);
    let d2 = delete("bob", &r1);
    let log = p.log(&[&t, &r1, &r2, &resolve, &reopen, &d1]);
    assert_eq!(p.threads(&log)[0].replies.len(), 2);
    assert_eq!(p.threads(&log)[0].resolved_by, None);
    let log = p.log(&[&t, &r1, &r2, &d2]);
    assert_eq!(p.threads(&log)[0].replies[0].body, "Thanks");
    let log = p.log(&[&t, &r1, &delete("owner", &r2)]);
    assert_eq!(p.threads(&log)[0].replies.len(), 1);
    // Deleting the comment removes its thread; later replies go nowhere.
    let r3 = reply("bob", &t, "Late");
    let log = p.log(&[&t, &r1, &delete("alice", &t), &r3]);
    assert!(p.threads(&log).is_empty());
    // A reply to a comment we can't see (e.g. from before the note was
    // shared with us) isn't shown.
    let log = p.log(&[&r1]);
    assert!(p.threads(&log).is_empty());
}

#[test]
fn unverified_records_are_dropped() {
    let p = People::new();
    let t = comment("alice", "Real");
    // Claims to be alice, signed by bob.
    let fake = reply("alice", &t, "Fake");
    let mut log = p.log(&[&t]);
    log.insert(
        Signed::sign(&p.keys["bob"], V, N, &fake).unwrap(),
        Some(2),
        1,
    )
    .unwrap();
    // Deleting alice's thread, claiming to be the owner, signed by bob.
    let del = record(
        "owner",
        Action::Delete {
            target: t.id.clone(),
        },
    );
    log.insert(
        Signed::sign(&p.keys["bob"], V, N, &del).unwrap(),
        Some(3),
        1,
    )
    .unwrap();
    let th = p.threads(&log);
    assert_eq!(th.len(), 1);
    assert!(th[0].replies.is_empty());

    // Authors we have no key for yet: their comments show (marked), but
    // what they'd change doesn't count.
    let carol = AccountSecret::generate();
    let c = reply("carol", &t, "Hi");
    let d = record(
        "carol",
        Action::Delete {
            target: t.id.clone(),
        },
    );
    let mut log = p.log(&[&t]);
    for (r, seq) in [(&c, 2), (&d, 3)] {
        log.insert(Signed::sign(&carol, V, N, r).unwrap(), Some(seq), 1)
            .unwrap();
    }
    let th = threads(
        &log,
        |e| match p.keys.get(&e.record.author) {
            Some(k) => e
                .signed
                .verify(&k.public(), V, N)
                .then_some(Trust::Verified),
            None => Some(Trust::Unknown),
        },
        |_| false,
    );
    assert_eq!(th.len(), 1);
    assert_eq!(th[0].replies[0].trust, Trust::Unknown);
}

fn people(names: &[(&str, &str)]) -> Vec<Person> {
    names
        .iter()
        .map(|(id, n)| (id.to_string(), n.to_string()))
        .collect()
}

#[test]
fn finding_mentions() {
    let p = people(&[
        ("u1", "Ann"),
        ("u2", "Ann Lee"),
        ("u3", "Bob"),
        ("u4", "Zoë"),
    ]);
    let f = find_mentions("@ann lee and @Bob, (@zoë) — @ann!", &p);
    assert_eq!(f.ids, ["u2", "u3", "u4", "u1"]);
    assert!(f.unknown.is_empty());
    // Not inside words or e-mail addresses, nor names that go on.
    let f = find_mentions("bob@example.com @Bobby x@Ann @Annie", &p);
    assert!(f.ids.is_empty(), "{f:?}");
    assert_eq!(f.unknown, ["Bobby", "Annie"]);
    // Each person once; nobody who isn't one of `people`.
    let f = find_mentions("@Bob @bob @carol. @ @", &p);
    assert_eq!(
        (f.ids, f.unknown),
        (vec!["u3".to_string()], vec!["carol".to_string()])
    );
    // Pieces to show.
    let pieces = split_mentions("Hi @Ann Lee, ask @Bob.", &p);
    assert_eq!(
        pieces,
        [
            ("Hi ", None),
            ("@Ann Lee", Some("u2")),
            (", ask ", None),
            ("@Bob", Some("u3")),
            (".", None)
        ]
    );
    assert_eq!(split_mentions("no one", &p), [("no one", None)]);
}

#[test]
fn records_mention_people_only_with_a_text() {
    let p = People::new();
    let c = comment("alice", "@bob look").mentioning(vec!["bob".into()]);
    let s = p.sign(&c);
    assert_eq!(s.decode().unwrap().mentions, ["bob"]);
    // Without mentions, the record reads as before the field existed.
    let plain = p.sign(&comment("alice", "x"));
    assert!(!String::from_utf8_lossy(&plain.record).contains("mentions"));
    let resolve = record(
        "alice",
        Action::Resolve {
            thread: c.id.clone(),
        },
    )
    .mentioning(vec!["bob".into()]);
    assert!(resolve.check().is_err());
    for bad in [
        vec!["bob".to_string(), "bob".into()],
        vec![String::new()],
        vec!["a\nb".into()],
    ] {
        assert!(comment("alice", "x").mentioning(bad).check().is_err());
    }
    let many = (0..=MAX_MENTIONS).map(|i| format!("u{i}")).collect();
    assert!(comment("alice", "x").mentioning(many).check().is_err());
}

#[test]
fn mentions_of_a_person() {
    let p = People::new();
    let t = comment("alice", "@bob?").mentioning(vec!["bob".into()]);
    let r1 = reply("owner", &t, "Thanks");
    let r2 = reply("alice", &t, "Me too");
    // Edited to mention bob; and a fake edit of r2 by someone else.
    let e1 = record(
        "owner",
        Action::Edit {
            target: r1.id.clone(),
            body: "Thanks @bob".into(),
        },
    )
    .mentioning(vec!["bob".into()]);
    let fake = record(
        "bob",
        Action::Edit {
            target: r2.id.clone(),
            body: "@bob".into(),
        },
    )
    .mentioning(vec!["bob".into()]);
    let own = reply("bob", &t, "@bob note to self").mentioning(vec!["bob".into()]);
    let log = p.log(&[&t, &r1, &r2, &e1, &fake, &own]);
    let th = p.threads(&log);
    assert_eq!(th[0].root.mentions, ["bob"]);
    assert_eq!(th[0].replies[0].mentions, ["bob"]);
    let m = mentions_of(&log, &th, "bob");
    let got: Vec<_> = m.iter().map(|m| (m.comment.as_str(), m.seq)).collect();
    assert_eq!(got, [(t.id.as_str(), 1), (r1.id.as_str(), 4)]);
    assert_eq!(
        (m[0].thread.as_str(), m[0].quote.as_str()),
        (t.id.as_str(), "text")
    );
    // Edited again without the mention: gone.
    let e2 = record(
        "owner",
        Action::Edit {
            target: r1.id.clone(),
            body: "Thanks".into(),
        },
    );
    let log = p.log(&[&t, &r1, &e1, &e2]);
    let m = mentions_of(&log, &p.threads(&log), "bob");
    assert_eq!(m.len(), 1);
    assert!(mentions_of(&log, &p.threads(&log), "alice").is_empty());
}

#[test]
fn mentions_read_and_unread() {
    let m = |comment: &str, seq: i64| Mention {
        thread: "t".into(),
        comment: comment.into(),
        author: "a".into(),
        body: String::new(),
        created: 0,
        seq,
        quote: String::new(),
        resolved: false,
    };
    let (a, b, c) = (m("a", 3), m("b", 5), m("c", 9));
    let mut r = MentionsRead::default();
    assert!(!r.is_read("v", &a));
    assert!(r.mark("v", &b) && !r.mark("v", &b));
    assert!(r.is_read("v", &b) && !r.is_read("v", &a));
    // All read: up to the newest, and single entries below it go.
    assert!(r.mark_all("v", &[a.clone(), b.clone()]));
    assert!(r.is_read("v", &a) && r.mentions_read.is_empty());
    assert!(!r.mark_all("v", std::slice::from_ref(&a)), "nothing new");
    assert!(
        !r.is_read("v", &c) && !r.is_read("w", &a),
        "newer, or another vault"
    );
    // Another device read c.
    let mut other = MentionsRead::default();
    other.mark("v", &c);
    other.mentions_seen.insert("w".into(), 4);
    r.merge(&other);
    assert!(r.is_read("v", &c) && r.is_read("w", &a));
    assert_eq!(r.mentions_seen["v"], 5);
    // In the preferences, beside other settings.
    let json = serde_json::json!({"favorites": [], "mentions_seen": {"v": 2}});
    let back: MentionsRead = serde_json::from_value(json).unwrap();
    assert_eq!(back.mentions_seen["v"], 2);
}

#[test]
fn times_in_utc() {
    assert_eq!(utc_minute(0), "1970-01-01 00:00 UTC");
    assert_eq!(utc_minute(1_792_677_780_000), "2026-10-22 14:03 UTC");
    assert_eq!(utc_minute(951_868_740_000), "2000-02-29 23:59 UTC");
    assert_eq!(utc_minute(1_709_251_200_000), "2024-03-01 00:00 UTC");
    assert_eq!(utc_minute(-60_000), "1969-12-31 23:59 UTC");
}

#[test]
fn threads_as_markdown() {
    let p = People::new();
    let doc = NoteDoc::new();
    doc.set_text("Buy milk and bread today");
    let on = |author: &str, start: usize, end: usize, body: &str| {
        let mut r = record(
            author,
            Action::Comment {
                body: body.into(),
                anchor: anchor(&doc, start, end).unwrap(),
            },
        );
        r.created = 1_792_677_780_000;
        r
    };
    let bread = on("bob", 13, 18, "Whole\n\ngrain?");
    let milk = on("alice", 4, 8, "Oat?");
    let mut answer = reply("bob", &milk, "Yes");
    answer.created = 1_792_681_380_000;
    let resolve = record(
        "alice",
        Action::Resolve {
            thread: milk.id.clone(),
        },
    );
    let log = p.log(&[&bread, &milk, &answer, &resolve]);
    let name = |u: &str| match u {
        "alice" => "Alice".to_string(),
        u => u.to_string(),
    };
    assert_eq!(to_markdown("Shopping", Some(&doc), &[], name), None);
    let md = to_markdown("Shopping", Some(&doc), &p.threads(&log), name).unwrap();
    assert_eq!(
        md,
        "# Comments on Shopping\n\n\
         ## On “milk”\n\n\
         *Resolved by Alice.*\n\n\
         **Alice** · 2026-10-22 14:03 UTC\n\n> Oat?\n\n\
         **bob** · reply · 2026-10-22 15:03 UTC\n\n> Yes\n\n\
         ## On “bread”\n\n\
         **bob** · 2026-10-22 14:03 UTC\n\n> Whole\n>\n> grain?\n"
    );
    // Its text deleted: said so, and last.
    doc.splice(4, 4, "");
    let md = to_markdown("Shopping", Some(&doc), &p.threads(&log), name).unwrap();
    assert!(md.find("“bread”").unwrap() < md.find("“milk”").unwrap());
    assert!(
        md.contains("“milk”\n\n*The text this is about has been deleted.*"),
        "{md}"
    );
    assert_eq!(export_path("Home/Plan.md"), "_comments/Home/Plan.md");
}

#[test]
fn anchors_follow_the_text() {
    let doc = NoteDoc::new();
    doc.set_text("Buy milk and bread today");
    let a = anchor(&doc, 4, 8).unwrap();
    assert_eq!(a.quote, "milk");
    assert_eq!(locate(&doc, &a), Some((4, 8)));
    // Edits before it, inside it, and right after and before it.
    doc.splice(0, 0, "Please ");
    doc.splice(12, 0, "y");
    doc.splice(16, 0, "!");
    doc.splice(11, 0, "[");
    assert_eq!(doc.text(), "Please Buy [myilk! and bread today");
    assert_eq!(locate(&doc, &a), Some((12, 17)));
    // Gone with its text.
    doc.splice(12, 5, "");
    assert_eq!(locate(&doc, &a), None);
    // Nothing selected, beyond the end, or inside a character.
    let doc = NoteDoc::new();
    doc.set_text("héllo");
    assert!(anchor(&doc, 2, 2).is_none());
    assert!(anchor(&doc, 0, 99).is_none());
    assert!(anchor(&doc, 2, 3).is_none());
    let long = NoteDoc::new();
    long.set_text(&"a".repeat(1000));
    assert_eq!(anchor(&long, 0, 1000).unwrap().quote.len(), MAX_QUOTE_CHARS);
}
