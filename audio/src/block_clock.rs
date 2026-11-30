//! The one number of the hub's block clock that the fill controller's cap depends on. The clock
//! itself stays in the hub (`intercom_hub::block_clock`), which re-exports this constant.

/// The most missed ticks one wake runs late: 4 blocks (21.3 ms at 256 frames / 48 kHz, design
/// 5980775411). Every VBAN leg's cap is derived from it ([`crate::vban_jitter::vban_cap_blocks`]:
/// the target + these ticks + the current one + one block of headroom), so the blocks that arrive
/// while the loop is up to 4 ticks late never trim a leg. Beyond this the part past the first four
/// is given up instead (the hub's `TickBatch::lost`).
pub const CATCHUP_MAX_BLOCKS: u64 = 4;
