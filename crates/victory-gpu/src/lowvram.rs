//! Low-VRAM mode: textures held under a line of the card's own budget, for
//! cards of 8 GB and less (`VICTORY_VRAM_LOW=1`, off by default; [`on`]).
//!
//! What lands in the PC's memory on such a card (the NON_LOCAL group of
//! `QueryVideoMemoryInfo`, "the PC's memory shared with it" on the memory
//! line): upload buffers (staging of textures, their 64 MiB blocks in
//! [`crate::pool`], scratch), readback buffers, the write-back buffers of
//! `Host::shared_buffer` that hold host copies of title memory
//! ([`crate::shadow`] windows and mirrors), and whatever of the card's own
//! memory the system moves out while the process is over its LOCAL budget
//! (textures, empty blocks, render targets, card copies of buffers). On an
//! RTX 4070 Laptop (budget 7,180 MB) the process stood at 6,921 MB of it,
//! with 6,373 MB of the PC's memory used by the card: the texture queue
//! fills the card to 90 % of its budget, 64 empty blocks (4 GiB) are kept
//! while under 85 %, and copies the sweep lets go only after ten minutes
//! idle below 85 %, so everything made without asking (render targets,
//! card copies of buffers) pushes the card past its budget and the system
//! moves memory out.
//!
//! With the mode on:
//! - streamed textures are made from the level that is at most 512 texels
//!   a side, 256 from the line on ([`cap`]; `VICTORY_TEXTURE_MAX` still wins);
//! - textures picked by index are made up to the line, not 90 % of the
//!   budget, beyond an unconditional floor of an eighth of it, at most 1 GiB
//!   ([`floor`]; `VICTORY_TEXTURE_ROOM_PERCENT` and
//!   `VICTORY_TEXTURE_BUDGET_MB` still win);
//! - the sweep lets idle host copies go after a minute 10 points below the
//!   line, and brings the card under it from there ([`keep`]);
//! - 4 empty blocks of textures are kept (not 64), and empty blocks of both
//!   kinds are let go at each sweep ([`SPARES`], [`STAGING_SPARES`]);
//! - staging buffers of textures go after 5 s idle at most
//!   ([`STAGING_IDLE_MS`]).
//!
//! Nothing here lets go of anything sooner than the defaults may: the
//! shortest idle time is the default's shortest (3 s, `host::vram_keep`),
//! and the blocks made ahead for lists already running (`pool` `Ripe`) stay
//! at least as many as the default keeps under pressure.

use std::sync::OnceLock;

/// `VICTORY_VRAM_LOW`: `1` turns the low-VRAM mode on; unset or anything
/// else: off, everything as before.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_VRAM_LOW").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                line_percent = line(),
                "low VRAM mode (VICTORY_VRAM_LOW=1): textures at most 512 texels a side (256 from the line), \
                 made and kept under the line of the card's budget, 4 empty texture blocks, staging let go after 5 s"
            );
        }
        on
    })
}

/// `VICTORY_VRAM_LOW_PERCENT`: the share of the card's own budget, in
/// percent, the mode keeps textures under (85; 60 to 95).
pub(crate) fn line() -> u64 {
    static LINE: OnceLock<u64> = OnceLock::new();
    *LINE.get_or_init(|| {
        std::env::var("VICTORY_VRAM_LOW_PERCENT")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(85, |p| p.clamp(60, 95))
    })
}

/// The longest side a streamed texture's host copy begins at, by the share
/// of the card's budget in use (`percent`): 512 below `line`, 256 from it.
pub(crate) fn cap(percent: u64, line: u64) -> u64 {
    if percent < line { 512 } else { 256 }
}

/// Bytes of host copies of textures the title fills that are made whatever
/// the card's use: an eighth of the budget, at most 1 GiB (the default's
/// quarter and 2 GiB is half of an 8 GB card's room).
pub(crate) fn floor(budget: Option<u64>) -> u64 {
    const MOST: u64 = 1 << 30;
    budget.map_or(MOST, |b| MOST.min(b / 8))
}

/// [`crate::host::vram_keep`] of the mode: how long a host copy must have
/// been idle to go, and how many bytes go at most. Below `line` less 10
/// points: a minute, all of them; below `line`: 5 s, down to `line` less
/// 10; from it: 3 s, down to `line` less 12.
pub(crate) fn keep(budget: u64, used: u64, line: u64) -> (u64, u64) {
    if budget == 0 {
        return (5_000, u64::MAX);
    }
    let share = |percent: u64| budget / 100 * percent;
    if used < share(line - 10) {
        (60_000, u64::MAX)
    } else if used < share(line) {
        (5_000, used - share(line - 10))
    } else {
        (3_000, used - share(line - 12))
    }
}

/// Empty blocks of textures kept (`pool` `SPARE_KEPT` is 64, `SPARE` 2):
/// also how many are made ahead at most.
pub(crate) const SPARES: usize = 4;

/// Empty blocks of staging buffers left at each sweep (upload memory, the
/// PC's).
pub(crate) const STAGING_SPARES: usize = 1;

/// The longest a staging buffer of a texture stays idle.
pub(crate) const STAGING_IDLE_MS: u64 = 5_000;

/// Every 30 s, one line of where the card's memory is (asked once a
/// second, with the card's memory as `QueryVideoMemoryInfo` gives it).
pub(crate) fn log(memory: Option<[u64; 4]>) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let next = NEXT.load(Relaxed);
    if now < next || NEXT.compare_exchange(next, now + 30_000, Relaxed, Relaxed).is_err() {
        return;
    }
    let Some([budget, used, shared_budget, shared]) = memory else { return };
    let [texture_blocks, staging_blocks] = crate::pool::memory();
    tracing::info!(
        "low VRAM mode: the card {} MB in use of a budget of {} MB (line {} %), the PC's memory shared with it {} MB \
         of {} MB; host textures {} MB (of them copies the title fills {} MB), blocks of textures {} MB, of staging \
         {} MB, staging of textures alive {} MB, copies of title buffers {} MB",
        used >> 20,
        budget >> 20,
        line(),
        shared >> 20,
        shared_budget >> 20,
        crate::resource::HOST_TEXTURES[1].load(Relaxed) >> 20,
        crate::resource::KINDS[1].load(Relaxed) >> 20,
        texture_blocks,
        staging_blocks,
        crate::texture::live_staging_bytes() >> 20,
        crate::shadow::live_span_bytes() >> 20,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cap_halves_from_the_line() {
        assert_eq!(cap(0, 85), 512);
        assert_eq!(cap(84, 85), 512);
        assert_eq!(cap(85, 85), 256);
        assert_eq!(cap(120, 85), 256);
    }

    #[test]
    fn the_floor_is_an_eighth_of_the_budget_at_most_a_gib() {
        assert_eq!(floor(Some(7180 << 20)), (7180 << 20) / 8);
        assert_eq!(floor(Some(16 << 30)), 1 << 30);
        assert_eq!(floor(None), 1 << 30);
    }

    #[test]
    fn copies_go_sooner_near_the_line_and_never_sooner_than_3_s() {
        let gib = 1u64 << 30;
        assert_eq!(keep(100 * gib, 74 * gib, 85), (60_000, u64::MAX));
        assert_eq!(keep(100 * gib, 80 * gib, 85), (5_000, 5 * gib));
        assert_eq!(keep(100 * gib, 90 * gib, 85), (3_000, 17 * gib));
        assert_eq!(keep(100 * gib, 120 * gib, 60), (3_000, 72 * gib));
        assert_eq!(keep(0, 7, 85), (5_000, u64::MAX));
        // The shortest is the default's shortest.
        assert!((0..200).all(|u| keep(100, u, 85).0 >= 3_000));
    }
}
