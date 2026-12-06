-- Post-quantum signatures for who gets a key (#79; docs/protocol.md §5.1):
-- a grant of a note's key carries the owner's ML-DSA-87 signature beside
-- the Ed25519 one, over the same statement. NULL: Ed25519 alone (grants
-- from before, or signed again without it).
ALTER TABLE object_keys ADD COLUMN pq_signature BLOB;
