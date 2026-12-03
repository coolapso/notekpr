-- Public links (docs/protocol.md §5.7): a note anyone with its link can
-- read, as an encrypted copy the server can't read. The link's read key is
-- in the link (after `#`), never here.

-- One link per note. `id` derives from `verify_key` (the link's Ed25519
-- public key, which signs each copy); `key_envelope` holds the link's keys
-- sealed under its maker's account key, for their apps only. `copy` and
-- `signature`: the copy as last put up (NULL: none yet, or none since
-- public notes were allowed again); `covers_seq`: how far in the vault's
-- log the maker's app was then.
CREATE TABLE public_links (
    id           TEXT PRIMARY KEY,
    vault_id     TEXT NOT NULL REFERENCES vaults(id) ON DELETE CASCADE,
    object_id    TEXT NOT NULL,
    verify_key   BLOB NOT NULL,
    key_envelope BLOB NOT NULL,
    created_by   TEXT NOT NULL,
    created_at   INTEGER NOT NULL,
    copy         BLOB,
    signature    BLOB,
    covers_seq   INTEGER NOT NULL DEFAULT 0,
    updated_at   INTEGER,
    UNIQUE (vault_id, object_id)
);
CREATE INDEX public_links_maker ON public_links(vault_id, created_by);

-- A copy's files, by the hash of their ciphertext; like attachments, in the
-- database (`data`) or the file store (`file_key`, `data` empty).
CREATE TABLE public_files (
    link_id    TEXT NOT NULL REFERENCES public_links(id) ON DELETE CASCADE,
    id         TEXT NOT NULL,
    vault_id   TEXT NOT NULL,
    size       INTEGER NOT NULL,
    data       BLOB NOT NULL,
    file_key   TEXT,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (link_id, id)
);
CREATE UNIQUE INDEX public_files_file_key ON public_files(file_key) WHERE file_key IS NOT NULL;

-- The ids of links that ended (turned off, taken down, their note or vault
-- deleted, their maker no longer an owner): never made again, so a link
-- that ended never works again.
CREATE TABLE public_links_gone (
    id TEXT PRIMARY KEY
);

-- A link ends when its maker stops being an owner of its vault, or leaves
-- it (their account deleted too), and when its note is deleted for good.
CREATE TRIGGER public_links_maker_left AFTER DELETE ON vault_members
BEGIN
    DELETE FROM public_links WHERE vault_id = OLD.vault_id AND created_by = OLD.user_id;
END;

CREATE TRIGGER public_links_maker_demoted AFTER UPDATE OF role ON vault_members
WHEN OLD.role = 'owner' AND NEW.role <> 'owner'
BEGIN
    DELETE FROM public_links WHERE vault_id = NEW.vault_id AND created_by = NEW.user_id;
END;

CREATE TRIGGER public_links_note_purged AFTER UPDATE OF purged_at ON objects
WHEN NEW.purged_at IS NOT NULL
BEGIN
    DELETE FROM public_links WHERE vault_id = NEW.vault_id AND object_id = NEW.id;
END;

-- vaults.storage_bytes counts copies and their files, as it counts the
-- rest of a vault's content.
CREATE TRIGGER public_copy_stored AFTER UPDATE OF copy ON public_links
BEGIN
    UPDATE vaults SET storage_bytes = storage_bytes
        + COALESCE(length(NEW.copy), 0) - COALESCE(length(OLD.copy), 0)
    WHERE id = NEW.vault_id;
END;

CREATE TRIGGER public_links_ended AFTER DELETE ON public_links
BEGIN
    UPDATE vaults SET storage_bytes = storage_bytes - COALESCE(length(OLD.copy), 0)
    WHERE id = OLD.vault_id;
    INSERT OR IGNORE INTO public_links_gone (id) VALUES (OLD.id);
END;

CREATE TRIGGER public_files_stored AFTER INSERT ON public_files
BEGIN
    UPDATE vaults SET storage_bytes = storage_bytes + NEW.size WHERE id = NEW.vault_id;
END;

CREATE TRIGGER public_files_removed AFTER DELETE ON public_files
BEGIN
    UPDATE vaults SET storage_bytes = storage_bytes - OLD.size WHERE id = OLD.vault_id;
END;

-- A file in the file store is deleted with its row, after the grace period
-- (as attachments' are, 0004_file_store.sql).
CREATE TRIGGER public_files_file_deleted AFTER DELETE ON public_files
WHEN OLD.file_key IS NOT NULL
BEGIN
    INSERT OR REPLACE INTO file_deletions (file_key, since, upload)
    VALUES (OLD.file_key, CAST(strftime('%s', 'now') AS INTEGER) * 1000, 0);
END;
