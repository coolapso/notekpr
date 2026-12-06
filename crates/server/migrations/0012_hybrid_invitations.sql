-- Post-quantum signatures for who gets a key (#79; docs/protocol.md §5.6):
-- an invitation and its acceptance each carry an ML-DSA-87 half beside the
-- Ed25519 signature, over the same statement. NULL: none yet (from before,
-- or not added by the signer's app yet: `PUT /invitations/{id}/pq-signature`).
ALTER TABLE invitations ADD COLUMN pq_signature BLOB;
ALTER TABLE invitations ADD COLUMN pq_acceptance BLOB;
