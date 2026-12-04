-- Post-quantum keys (#77, #78; docs/protocol.md §4.1).

-- An account's KEM key (ML-KEM-1024 + P-384) and ML-DSA-87 key, both
-- derived from its secret, with the four signatures that introduce them:
-- set once, by the first of its apps that upgrades. NULL: not yet.
ALTER TABLE account_keys ADD COLUMN kem_suite INTEGER;
ALTER TABLE account_keys ADD COLUMN kem_public BLOB;
ALTER TABLE account_keys ADD COLUMN ml_dsa_public BLOB;
ALTER TABLE account_keys ADD COLUMN ml_dsa_by_ed25519 BLOB;
ALTER TABLE account_keys ADD COLUMN ml_dsa_by_ml_dsa BLOB;
ALTER TABLE account_keys ADD COLUMN kem_by_ed25519 BLOB;
ALTER TABLE account_keys ADD COLUMN kem_by_ml_dsa BLOB;

-- A device's own KEM key and the account's approval covering it
-- (`device-approval-v2`); its `account_envelope` is then sealed to it.
-- NULL: the device hasn't upgraded.
ALTER TABLE devices ADD COLUMN kem_public BLOB;
ALTER TABLE devices ADD COLUMN kem_approval BLOB;
