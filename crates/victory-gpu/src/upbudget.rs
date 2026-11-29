//! A ceiling on the upload memory (the PC's memory the card reads, mapped
//! write-combined) that we keep for reuse: `VICTORY_UPLOAD_BUDGET_MB=<n>`.
//! Unset (the default), nothing changes.
//!
//! On a 16 GB PC (run of 2026-11-29, a diagnostics build) the memory map
//! showed 8,107 MB write-combined, 924 MB of it in memory, the rest paged
//! out: 62 allocations of 64 MB, 70 of 32 MB, one of 512 MB, 17 of 8 MB,
//! while only 46 MB of texture staging was alive. Upload memory made since
//! the start was 6,659 MB in all, so nearly all of it was still held. What
//! keeps it, and what the budget does to each:
//!
//! - the blocks of 64 MiB the staging buffers of textures are cut from
//!   (`crate::pool`): a block goes only when every piece in it is back, and
//!   a few staging buffers of textures sampled every frame, spread over the
//!   blocks the world's load made, keep them all. With the budget the blocks
//!   take at most [`staging_share`] (a staging buffer past that gets an
//!   allocation of its own, freed with it), pieces go to the fullest block
//!   with room, at most one empty block is kept, and while the blocks are
//!   over their share the emptiest one is drained: no new pieces go there,
//!   the staging buffers in it that no list holds are let go (made anew,
//!   elsewhere, at their next use), and once its pieces have rested it goes.
//! - the memory submissions send up from (`crate::host::send`, sizes of
//!   powers of two from 8 MiB, up to 768 MiB of them kept idle): at most
//!   [`send_share`] kept, and one idle for [`IDLE_MS`] goes.
//! - the lists' scratch chunks no list holds (`crate::host`): at most
//!   [`scratch_share`] kept.
//!
//! What lists and submissions in the air hold is not limited: only what is
//! kept for later. Nothing given back is used again or freed earlier than
//! before (the pool's rest after a piece comes back; send memory and scratch
//! chunks come back only once their submission has run).
//!
//! Suggested on a PC with 16 GB: `VICTORY_UPLOAD_BUDGET_MB=1024`.

use std::sync::OnceLock;

/// The budget in bytes, if one is set (`VICTORY_UPLOAD_BUDGET_MB=<n>`, in
/// MiB; 0 or a word that is no number: none, as before).
pub(crate) fn budget() -> Option<u64> {
    static BUDGET: OnceLock<Option<u64>> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let mb = parse(std::env::var("VICTORY_UPLOAD_BUDGET_MB").ok().as_deref())?;
        tracing::info!(
            mb,
            staging_mb = staging_share(mb << 20) >> 20,
            send_mb = send_share(mb << 20) >> 20,
            scratch_mb = scratch_share(mb << 20) >> 20,
            "upload memory kept for reuse is held to a budget (VICTORY_UPLOAD_BUDGET_MB)"
        );
        Some(mb << 20)
    })
}

fn parse(value: Option<&str>) -> Option<u64> {
    // (Up to 2^24 MiB, 16 TiB: more would not fit in bytes.)
    value?.trim().parse::<u64>().ok().filter(|&mb| mb > 0 && mb < 1 << 24)
}

/// Milliseconds a kept memory of submissions' sends may lie unused.
pub(crate) const IDLE_MS: u64 = 10_000;

/// The share of the staging blocks: half, and one block at least.
pub(crate) fn staging_share(budget: u64) -> u64 {
    (budget / 2).max(64 << 20)
}

/// The share of send memory kept idle: a quarter.
pub(crate) fn send_share(budget: u64) -> u64 {
    budget / 4
}

/// The share of scratch chunks kept idle: an eighth.
pub(crate) fn scratch_share(budget: u64) -> u64 {
    budget / 8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_megabytes_and_off_without_a_number() {
        assert_eq!(parse(None), None);
        assert_eq!(parse(Some("")), None);
        assert_eq!(parse(Some("0")), None);
        assert_eq!(parse(Some("lots")), None);
        assert_eq!(parse(Some(" 1024 ")), Some(1024));
        assert_eq!(parse(Some("17592186044416")), None);
    }

    #[test]
    fn the_shares_fit_in_the_budget() {
        let b = 1024u64 << 20;
        assert_eq!(staging_share(b), 512 << 20);
        assert_eq!(send_share(b), 256 << 20);
        assert_eq!(scratch_share(b), 128 << 20);
        assert!(staging_share(b) + send_share(b) + scratch_share(b) <= b);
        // A tiny budget still lets one staging block be.
        assert_eq!(staging_share(16 << 20), 64 << 20);
    }
}
