# yrs 0.28.2, patched

This is yrs 0.28.2 (https://github.com/y-crdt/y-crdt, MIT license — see the
upstream repository's LICENSE) with fixes for panics and memory errors
found by fuzzing notekpr (`fuzz/`, target `crdt`). A panic in the browser
build aborts the whole app, and CRDT updates come from other people, so any
vault member (or a recipient with editing rights) could crash everyone's
tabs with a crafted update.

Wired in through `[patch.crates-io]` in the workspace `Cargo.toml` (and
`fuzz/Cargo.toml`). Every change is marked `notekpr patch` in the source:

* `block_store.rs` `ClientBlockList::find_index`: plain binary search (the
  original divided by a block's end clock, which can be 0, and underflowed
  `mid - 1`).
* `update.rs` `Update::integrate`, `block_store.rs` `BlockStore::fits` and
  `BlockStore::push`, `error.rs` `UpdateError::Misplaced`: a block goes only
  where the store can place it, after its client's last block or inside a
  skip that covers all of it. Anything else is refused before
  `integrate_item` links it into its neighbours, and `push` aborts rather
  than drop a block it can't place: dropping a linked item frees memory the
  document still points at (and so would a panic, unwinding). The
  original unwrapped the lookup and subtracted clocks without checks. The
  gap before a block sent out of order is counted in unsigned clocks (the
  original subtracted them as `i32`, wrong from clock 2^31 on).
* `transaction.rs` `TransactionMut::apply_update` (`keep_pending`): a
  pending update and delete set whose retry fails are put back (the
  original dropped them, and with them others' changes still waiting,
  which a snapshot then left out for good).
* `block_store.rs` `ClientBlockList::squash_left`: a parent without the
  squashed item's key is left alone (the original unwrapped the entry).
* `block.rs` `Item::gc` and `ItemContent::all_deleted`: a deleted type that
  still holds something live is not garbage collected (deleting a type
  deletes all it holds, so only a crafted update leaves one). The original
  freed the type and its deleted contents anyway while the live ones still
  pointed at them; the commit then wrote into that memory, merging the live
  ones (AddressSanitizer shows it every time; without it, a crash now and
  then on macOS).
* `update.rs` `Update::decode` and `id_set.rs` `Range::decode`: refuse what
  breaks the store's invariants later (and panicked while committing or
  encoding): a client listed twice, empty blocks of any kind (upstream
  refuses only empty skip and GC blocks, in `decode_block`), block clocks
  from `MAX_CLOCK` (2^31) on and delete ranges past `u32::MAX`. Anyone can
  send blocks under another app's client id; clocks up to `u32::MAX` left
  that app's next edit no room.
* `block.rs` `TransactionMut::integrate_item` and `ItemPtr::try_squash`
  (the patch in y-crdt issue #806, section 7): a block whose neighbours
  are in another list is kept as garbage collected instead of being linked
  in, and blocks of different lists don't merge. A block repeating known
  clocks under another parent got its origin from trimming, so it was
  linked into the wrong list and recorded under its own parent's key; the
  commit merged it away, and the next update read the freed block through
  that key (a use-after-free).
* `block.rs` `ItemContent::decode`: no subdocuments (notekpr never makes
  them). Deleting one could free the item holding it before the commit
  destroyed the subdocument, which then read that item (a use-after-free
  reported in y-crdt issue #806, section 8, with no upstream fix yet).
* Decoders (`update.rs`, `any.rs`, `block.rs`, `state_vector.rs`): reserve at
  most `encoding::read::PREALLOC_LIMIT` elements up front for counts read
  from input (a fallible reservation still allocated and initialised
  gigabytes for a few bytes declaring a huge count); collections grow as
  elements are read.
* `lib.rs`: `#![allow(warnings)]`, built like a registry dependency (whose
  warnings cargo caps), so its own warnings don't drown ours.

The crate's files are as published (its `Cargo.lock` and
`.cargo_vcs_info.json` aren't copied). To upgrade: diff this directory
against the release it was copied from (above), apply that diff to the new
release, and check each change still fits the code around it.

Drop this directory once upstream releases equivalent fixes.
