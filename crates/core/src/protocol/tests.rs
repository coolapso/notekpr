use super::*;

#[test]
fn an_account_page_is_a_plain_web_address() {
    for (url, host) in [
        ("https://account.notekpr.md", "account.notekpr.md"),
        ("https://auth.home.lan:9091/#/settings", "auth.home.lan"),
        ("HTTP://192.168.1.2/user?tab=2fa", "192.168.1.2"),
        ("http://[::1]:8080/", "[::1]"),
        ("https://[2001:db8::1]/", "[2001:db8::1]"),
        ("https://auth.home.lan:65535/", "auth.home.lan"),
        ("http://10.0.0.2:9091/", "10.0.0.2"),
        ("https://web2.example.com/", "web2.example.com"),
    ] {
        assert_eq!(account_page_host(url), Some(host), "{url}");
    }
    for url in [
        "",
        "account.notekpr.md",
        "javascript:alert(1)",
        "data:text/html,hi",
        "ftp://files.example.com",
        "https://",
        "https://account.notekpr.md@elsewhere.example/",
        "https://exa mple.com",
        "https://example.com/\n",
        "https://example.com:port/",
        "https://-bad.example/",
        "https://[nothost]/",
        "https://[1234]/",
        "https://example.com:99999/",
        "https://example.com:0/",
        "http://0x7f000001/",
        "http://2130706433/",
        "http://127.1/",
        "http://0177.0.0.1/",
        "http://example.0x10/",
        "https://evil.example\\@account.notekpr.md",
    ] {
        assert_eq!(account_page_host(url), None, "{url:?}");
    }
}

#[test]
fn the_account_page_says_where_it_goes_unless_told_otherwise() {
    let mut s = InstanceSettings::default();
    assert_eq!(AccountPage::from_settings(&s), None);
    s.apply(&InstanceSettingsUpdate {
        account_page_url: Some(" https://account.notekpr.md/ ".into()),
        ..Default::default()
    });
    assert!(s.check().is_ok());
    let page = AccountPage::from_settings(&s).unwrap();
    assert_eq!(page.url, "https://account.notekpr.md/");
    assert_eq!(page.label, "Account at account.notekpr.md");
    s.account_page_label = "Plan & billing".into();
    assert_eq!(
        AccountPage::from_settings(&s).unwrap().label,
        "Plan & billing"
    );
    // Refused: not a web address, or a label too long or on two lines.
    s.account_page_url = "javascript:alert(1)".into();
    assert!(s.check().is_err());
    s.account_page_url = String::new();
    s.account_page_label = "x".repeat(61);
    assert!(s.check().is_err());
    s.account_page_label = "two\nlines".into();
    assert!(s.check().is_err());
    // Older documents have neither.
    let old: InstanceSettings = serde_json::from_str("{}").unwrap();
    assert_eq!(
        (old.account_page_url, old.account_page_label),
        (String::new(), String::new())
    );
}

#[test]
fn ws_messages_are_tagged() {
    let m = ClientMessage::Push {
        vault_id: "v".into(),
        updates: vec![PushUpdate {
            object_id: "o".into(),
            client_update_id: "c".into(),
            payload: vec![1, 2, 3],
            signature: None,
            kind: ObjectKind::Note,
        }],
    };
    let s = serde_json::to_string(&m).unwrap();
    assert!(s.contains(r#""type":"push""#));
    assert!(s.contains(r#""payload":"AQID""#));
    let back: ClientMessage = serde_json::from_str(&s).unwrap();
    assert!(matches!(back, ClientMessage::Push { .. }));
}

#[test]
fn apps_say_which_version_they_are() {
    assert!(!crate::VERSION.is_empty());
    assert_eq!(app_id("web"), format!("web/{}", crate::VERSION));
    let m = ClientMessage::Auth {
        token: "t".into(),
        app: Some(app_id("cli")),
    };
    let s = serde_json::to_string(&m).unwrap();
    assert!(s.contains(&format!(r#""app":"cli/{}""#, crate::VERSION)));
    // Older apps authenticate without it.
    let old: ClientMessage = serde_json::from_str(r#"{"type":"auth","token":"t"}"#).unwrap();
    assert!(matches!(old, ClientMessage::Auth { app: None, .. }));
}

#[test]
fn roles_read_as_they_are_written() {
    for r in [Role::Owner, Role::Admin, Role::Editor, Role::Viewer] {
        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(json, format!("\"{}\"", r.as_str()));
        assert_eq!(serde_json::from_str::<Role>(&json).unwrap(), r);
        assert_eq!(Role::parse(r.as_str()), Some(r));
    }
    // Admins write and run the vault's tasks; only the owner manages it.
    assert!(Role::Admin.can_write() && Role::Admin.can_administer());
    assert!(!Role::Admin.can_manage());
    assert!(Role::Editor.can_write() && !Role::Editor.can_administer());
    assert!(Role::Owner.can_administer() && Role::Owner.can_manage());
}

#[test]
fn roles_from_newer_releases_are_kept_and_may_do_nothing() {
    let r: Role = serde_json::from_str(r#""commenter""#).unwrap();
    assert_eq!(r, Role::Other("commenter".into()));
    assert!(!r.is_known() && !r.can_write() && !r.can_administer() && !r.can_manage());
    assert_eq!(r.as_str(), "commenter");
    assert_eq!(serde_json::to_string(&r).unwrap(), r#""commenter""#);
    assert_eq!(Role::parse("commenter"), None);
    // A response naming one still reads.
    let m = MemberInfo {
        user: PublicUser {
            id: "u".into(),
            display_name: "U".into(),
            email: None,
            kind: PrincipalKind::Human,
            account_key: None,
        },
        role: Role::Editor,
        has_current_key: true,
        added_at: 0,
        added_by: None,
    };
    let json = serde_json::to_string(&m)
        .unwrap()
        .replace("editor", "commenter");
    let m: MemberInfo = serde_json::from_str(&json).unwrap();
    assert_eq!(m.role.as_str(), "commenter");
}

#[test]
fn reasons_and_events_from_newer_releases_still_read() {
    let mode: ServerMessage =
        serde_json::from_str(r#"{"type":"mode","read_only":"maintenance"}"#).unwrap();
    assert!(matches!(
        mode,
        ServerMessage::Mode {
            read_only: Some(ReadOnly::Other)
        }
    ));
    let m: ServerMessage =
        serde_json::from_str(r#"{"type":"vault_event","vault_id":"v","event":"archived"}"#)
            .unwrap();
    assert!(matches!(
        m,
        ServerMessage::VaultEvent {
            event: VaultEventKind::Other,
            ..
        }
    ));
    let m: ServerMessage = serde_json::from_str(
        r#"{"type":"object_event","vault_id":"v","object_id":"n","event":"locked"}"#,
    )
    .unwrap();
    assert!(matches!(
        m,
        ServerMessage::ObjectEvent {
            event: ObjectEventKind::Other,
            ..
        }
    ));
    let m: ServerMessage =
        serde_json::from_str(r#"{"type":"user_event","event":"moved"}"#).unwrap();
    assert!(matches!(
        m,
        ServerMessage::UserEvent {
            event: UserEventKind::Other
        }
    ));
    // Known ones read as before.
    let m: ServerMessage =
        serde_json::from_str(r#"{"type":"mode","read_only":"storage_full"}"#).unwrap();
    assert!(matches!(
        m,
        ServerMessage::Mode {
            read_only: Some(ReadOnly::StorageFull)
        }
    ));
}

#[test]
fn limits_are_numbers_or_words() {
    let json = |v: &str| serde_json::from_str::<serde_json::Value>(v).unwrap();
    assert_eq!(serde_json::to_value(Limit::Max(3)).unwrap(), json("3"));
    assert_eq!(
        serde_json::to_value(Limit::Unlimited).unwrap(),
        json(r#""unlimited""#)
    );
    assert_eq!(serde_json::from_str::<Limit>("0").unwrap(), Limit::Max(0));
    assert_eq!(
        serde_json::from_str::<Limit>(r#""unlimited""#).unwrap(),
        Limit::Unlimited
    );
    // A setting has no default to fall back on; negative numbers aren't limits.
    assert!(serde_json::from_str::<Limit>(r#""default""#).is_err());
    assert!(serde_json::from_str::<Limit>("-1").is_err());
    assert!(serde_json::from_str::<Limit>("null").is_err());

    for (a, s) in [
        (Allowance::Default, r#""default""#),
        (Allowance::Unlimited, r#""unlimited""#),
        (Allowance::Max(2), "2"),
    ] {
        assert_eq!(serde_json::to_value(a).unwrap(), json(s));
        assert_eq!(serde_json::from_str::<Allowance>(s).unwrap(), a);
    }
    assert_eq!(Allowance::Default.resolve(Limit::Max(1)), Limit::Max(1));
    assert_eq!(Allowance::Max(5).resolve(Limit::Max(1)), Limit::Max(5));
    assert_eq!(
        Allowance::Unlimited.resolve(Limit::Max(1)),
        Limit::Unlimited
    );
    assert!(Limit::Max(1).allows_one_more(0));
    assert!(!Limit::Max(1).allows_one_more(1));
    assert!(!Limit::Max(0).allows_one_more(0));
    assert!(Limit::Unlimited.allows_one_more(u64::MAX));
}

#[test]
fn a_vault_is_full_at_its_limit() {
    assert!(!Limit::Max(1).reached_mb(MIB - 1));
    assert!(Limit::Max(1).reached_mb(MIB));
    assert!(Limit::Max(0).reached_mb(0));
    assert!(!Limit::Unlimited.reached_mb(u64::MAX));
    assert!(!Limit::Max(u64::MAX).reached_mb(u64::MAX - 1));
    let v: VaultInfo = serde_json::from_value(serde_json::json!({
        "id": "v", "owner_id": "u", "role": "owner", "encrypted_meta": "",
        "key_epoch": 1, "head_seq": 0, "archived": false, "member_count": 1,
        "created_at": 0, "updated_at": 0,
        "storage_bytes": 2 * MIB, "storage_limit_mb": 2,
    }))
    .unwrap();
    assert!(v.is_full());
    // From servers without storage limits: never full.
    let mut v: serde_json::Value = serde_json::to_value(&v).unwrap();
    v.as_object_mut().unwrap().remove("storage_limit_mb");
    assert!(!serde_json::from_value::<VaultInfo>(v).unwrap().is_full());
}

#[test]
fn settings_fill_in_what_is_missing() {
    let s: InstanceSettings = serde_json::from_str(r#"{"max_vaults": 10}"#).unwrap();
    assert_eq!(
        s,
        InstanceSettings {
            max_vaults: Limit::Max(10),
            ..Default::default()
        }
    );
    assert_eq!(s.agents_per_user, Limit::Max(DEFAULT_AGENTS_PER_USER));
    assert_eq!(
        s.quick_notes_per_user,
        Limit::Max(DEFAULT_QUICK_NOTES_PER_USER)
    );
    let mut s = InstanceSettings::default();
    s.apply(&serde_json::from_str(r#"{"read_only": true, "vaults_per_user": 1}"#).unwrap());
    assert!(s.read_only);
    assert_eq!(s.vaults_per_user, Limit::Max(1));
    assert_eq!(s.max_users, Limit::Unlimited);
    s.apply(&serde_json::from_str(r#"{"quick_notes_per_user": "unlimited"}"#).unwrap());
    assert_eq!(s.quick_notes_per_user, Limit::Unlimited);
    assert_eq!(s.vaults_per_user, Limit::Max(1));
}

#[test]
fn sizes_and_lifetimes_are_settings_too() {
    // Settings stored before they were: what the flags' defaults were.
    let s: InstanceSettings = serde_json::from_str(r#"{"max_vaults": 10}"#).unwrap();
    assert_eq!(s.max_attachment_bytes(), 25 * MIB);
    assert_eq!(s.max_update_bytes(), 2048 * 1024);
    assert_eq!(s.max_snapshot_bytes(), 32 * MIB);
    assert_eq!(s.purge_undo_ms(), 30 * DAY_MS);
    assert_eq!(s.user_directory, UserDirectory::Private);
    assert_eq!(s.invitation_days, 14);
    assert_eq!(
        s.invitations_pending,
        Limit::Max(DEFAULT_INVITATIONS_PENDING)
    );
    assert_eq!(s.check(), Ok(()));

    let mut s = s;
    s.apply(
        &serde_json::from_str(
            r#"{"max_update_kb": 4096, "user_directory": "search", "purge_undo_days": 0}"#,
        )
        .unwrap(),
    );
    assert_eq!(s.max_snapshot_bytes(), 64 * MIB);
    assert_eq!(s.user_directory, UserDirectory::Search);
    assert_eq!(s.purge_undo_ms(), 0);
    assert_eq!(s.max_attachment_mb, 25);
    // Never below the update limit.
    s.apply(&serde_json::from_str(r#"{"max_snapshot_kb": 100}"#).unwrap());
    assert_eq!(s.max_snapshot_bytes(), s.max_update_bytes());
    // The way that went (finding people only by their exact address)
    // is the private directory now, in either spelling.
    for old in [
        r#"{"user_directory": "exact_email"}"#,
        r#"{"user_directory": "exact-email"}"#,
    ] {
        let u: InstanceSettingsUpdate = serde_json::from_str(old).unwrap();
        assert_eq!(u.user_directory, Some(UserDirectory::Private));
    }
    // Invitations wait 1 to 90 days.
    for (days, ok) in [(0, false), (1, true), (90, true), (91, false)] {
        let s = InstanceSettings {
            invitation_days: days,
            ..Default::default()
        };
        assert_eq!(s.check().is_ok(), ok, "{days}");
    }
    // A newer release's way still reads (the server starts), but isn't
    // set.
    let s: InstanceSettings =
        serde_json::from_str(r#"{"user_directory": "by_invitation"}"#).unwrap();
    assert_eq!(s.user_directory, UserDirectory::Other);
    assert!(s.check().is_err());

    for bad in [
        r#"{"max_update_kb": 4}"#,
        r#"{"max_attachment_mb": 0}"#,
        r#"{"snapshot_retention": 1}"#,
        r#"{"rate_limit_rps": 0}"#,
        r#"{"session_ttl_days": 0}"#,
        r#"{"agent_token_ttl_secs": 10}"#,
    ] {
        let mut s = InstanceSettings::default();
        s.apply(&serde_json::from_str(bad).unwrap());
        assert!(s.check().is_err(), "{bad}");
    }
    let mut s = InstanceSettings::default();
    s.apply(
        &serde_json::from_str(r#"{"snapshot_cooldown_secs": 0, "keep_deleted_files_days": 0}"#)
            .unwrap(),
    );
    assert_eq!(s.check(), Ok(()));
}

#[test]
fn only_ones_own_quick_notes_count() {
    let mine = VaultInfo {
        id: "q".into(),
        owner_id: "me".into(),
        role: Role::Owner,
        encrypted_meta: vec![],
        key_epoch: 1,
        head_seq: 0,
        archived: false,
        member_count: 1,
        created_at: 0,
        updated_at: 0,
        viewers_comment: false,
        kind: VaultKind::QuickNotes,
        note_limit: Limit::Max(20),
        drawing_limit: Limit::Unlimited,
        storage_bytes: 0,
        storage_limit_mb: Limit::Unlimited,
        rotation_pending: false,
        notes_rotation_pending: vec![],
    };
    assert!(mine.is_own_quick_notes("me"));
    assert!(!mine.is_own_quick_notes("you"));
    let shared = VaultInfo {
        member_count: 2,
        ..mine.clone()
    };
    assert!(!shared.is_own_quick_notes("me"));
    let theirs = VaultInfo {
        owner_id: "you".into(),
        role: Role::Editor,
        ..mine.clone()
    };
    assert!(!theirs.is_own_quick_notes("me"));
    let regular = VaultInfo {
        kind: VaultKind::Regular,
        ..mine
    };
    assert!(!regular.is_own_quick_notes("me"));
}

#[test]
fn vault_kinds_default_to_regular() {
    let req: CreateVaultRequest = serde_json::from_value(serde_json::json!({
        "id": "v1",
        "encrypted_meta": "AA==",
        "key_envelope": {"user_id": "u", "epoch": 1, "envelope": "AA=="},
    }))
    .unwrap();
    assert_eq!(req.kind, VaultKind::Regular);
    // Regular is the default and isn't written out (older servers).
    assert!(serde_json::to_value(&req).unwrap().get("kind").is_none());
    let quick = CreateVaultRequest {
        kind: VaultKind::QuickNotes,
        ..req
    };
    assert_eq!(
        serde_json::to_value(&quick).unwrap()["kind"],
        serde_json::json!("quick_notes")
    );
    for k in [VaultKind::Regular, VaultKind::QuickNotes] {
        assert_eq!(VaultKind::parse(k.as_str()), Some(k));
    }
    assert_eq!(VaultKind::parse("other"), None);
    assert!(VaultKind::QuickNotes.is_section());
    assert!(!VaultKind::Regular.is_section() && !VaultKind::Other.is_section());
}

#[test]
fn vault_kinds_from_newer_releases_still_read() {
    let mut v = serde_json::json!({
        "id": "v", "owner_id": "u", "role": "owner", "encrypted_meta": "",
        "key_epoch": 1, "head_seq": 0, "archived": false, "member_count": 1,
        "created_at": 0, "updated_at": 0, "kind": "quick_notes",
    });
    let info: VaultInfo = serde_json::from_value(v.clone()).unwrap();
    assert!(info.is_own_quick_notes("u"));
    assert!(!info.is_own_quick_notes("someone else"));
    v["kind"] = "boards".into();
    let info: VaultInfo = serde_json::from_value(v).unwrap();
    assert_eq!(info.kind, VaultKind::Other);
    assert!(!info.is_own_quick_notes("u") && !info.kind.is_section());
    // Older servers say nothing of drawings: no limit.
    assert_eq!(info.drawing_limit, Limit::Unlimited);
}

#[test]
fn objects_are_notes_unless_said_otherwise() {
    // Notes say nothing new: older servers and apps see what they know.
    let update = PushUpdate {
        object_id: "o".into(),
        client_update_id: "c".into(),
        payload: vec![1],
        signature: None,
        kind: ObjectKind::Note,
    };
    let json = serde_json::to_value(&update).unwrap();
    assert!(json.get("kind").is_none());
    let back: PushUpdate = serde_json::from_value(json).unwrap();
    assert_eq!(back.kind, ObjectKind::Note);
    let drawing = PushUpdate {
        kind: ObjectKind::Drawing,
        ..update
    };
    assert_eq!(
        serde_json::to_value(&drawing).unwrap()["kind"],
        serde_json::json!("drawing")
    );
    // A key says what it is for.
    let key: ObjectKeyUpdate = serde_json::from_value(serde_json::json!({
        "epoch": 1, "vault_envelope": "AA==", "envelopes": [], "encrypted_meta": "AA==",
    }))
    .unwrap();
    assert_eq!(key.kind, ObjectKind::Note);
    let json = serde_json::to_value(&key).unwrap();
    assert!(json.get("kind").is_none());
    let drawing = ObjectKeyUpdate {
        kind: ObjectKind::Drawing,
        ..key
    };
    let json = serde_json::to_value(&drawing).unwrap();
    assert_eq!(json["kind"], serde_json::json!("drawing"));
    let back: ObjectKeyUpdate = serde_json::from_value(json).unwrap();
    assert_eq!(back.kind, ObjectKind::Drawing);
    for k in [ObjectKind::Note, ObjectKind::Drawing] {
        assert_eq!(ObjectKind::parse(k.as_str()), Some(k));
    }
}

#[test]
fn drawings_are_limited_per_vault() {
    let s = InstanceSettings::default();
    // Self-hosters have no limit on drawings.
    assert_eq!(s.drawings_per_vault, Limit::Unlimited);
    let mut s: InstanceSettings = serde_json::from_str("{}").unwrap();
    s.apply(
        &serde_json::from_str(r#"{"drawings_per_vault": 1, "storage_per_vault_mb": 9}"#).unwrap(),
    );
    assert_eq!(s.drawings_per_vault, Limit::Max(1));
    assert_eq!(s.storage_default(VaultKind::Regular), Limit::Max(9));
    // A vault's own allowance changes alone.
    let u: AdminUpdateVault = serde_json::from_str(r#"{"drawing_allowance": 3}"#).unwrap();
    assert_eq!(
        (u.drawing_allowance, u.storage_allowance),
        (Some(Allowance::Max(3)), None)
    );
}
