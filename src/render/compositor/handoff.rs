//! Seamless native handoff validation and adaptive post-slide hold scheduling.
//!
//! Ensures the compositor never reveals a native window until its native
//! extended frame bounds, DPI, content readiness, and corner/border geometry
//! align cleanly, while keeping responsive apps fast and hung apps bounded.

use crate::layout::Rect;
use crate::render::compositor::state::{HandoffReason, WaitReason};

const NS_PER_MS: u64 = 1_000_000;
pub const HANDOFF_BOUNDS_TOLERANCE_PX: u32 = 2;
pub const ALIGNED_CROSSFADE_NS: u64 = 16 * NS_PER_MS;
pub const COLD_ENTER_MIN_HOLD_NS: u64 = 16 * NS_PER_MS;
pub const ENTER_PROBE_DELAY_NS: u64 = 16 * NS_PER_MS;
pub const BASE_REPAINT_LIMIT_NS: u64 = 120 * NS_PER_MS;
pub const BASE_TRANSFER_EXTRA_NS: u64 = 260 * NS_PER_MS;
pub const LARGE_REFLOW_DELTA_PX: i32 = 180;
pub const LARGE_REFLOW_MIN_BUDGET_NS: u64 = 520 * NS_PER_MS;
pub const REVERSAL_MAX_EXTRA_NS: u64 = 640 * NS_PER_MS;

/// Classification of how a tile's geometry changes across a transition.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum TileTransitionShape {
    /// Constant size move / swap / workspace slide.
    ConstantSize,
    /// Opening pop-in scale/fade.
    PopIn,
    /// Closing pop-out scale/fade using a retained validated still.
    PopOut,
    /// Leaving a display during a cross-monitor transfer.
    MonitorLeave,
    /// Entering a display during a cross-monitor transfer.
    MonitorEnter { cached_dest: bool },
    /// Pure shrink (`to.w <= from.w && to.h <= from.h`).
    Shrink,
    /// Pure grow (`to.w >= from.w && to.h >= from.h`, at least one axis strictly larger).
    Grow { cached_dest: bool, is_divider: bool },
    /// Mixed aspect-ratio change (one axis grows while the other shrinks: Rows <-> Columns).
    Reshape { cached_dest: bool },
}

impl TileTransitionShape {
    #[allow(clippy::too_many_arguments)]
    pub fn classify(
        from: Rect,
        to: Rect,
        is_enter: bool,
        is_leave: bool,
        is_popin: bool,
        is_popout: bool,
        is_divider: bool,
        cached_dest: bool,
    ) -> Self {
        if is_popout {
            return Self::PopOut;
        }
        if is_popin {
            return Self::PopIn;
        }
        if is_leave {
            return Self::MonitorLeave;
        }
        if is_enter {
            return Self::MonitorEnter { cached_dest };
        }
        let dw = to.width.abs_diff(from.width);
        let dh = to.height.abs_diff(from.height);
        if dw <= 2 && dh <= 2 {
            return Self::ConstantSize;
        }
        if to.width <= from.width && to.height <= from.height {
            Self::Shrink
        } else if to.width >= from.width && to.height >= from.height {
            Self::Grow {
                cached_dest,
                is_divider,
            }
        } else {
            Self::Reshape { cached_dest }
        }
    }

    /// True if the transition exposes new window pixels that the app must paint.
    pub fn exposes_new_pixels(self) -> bool {
        matches!(
            self,
            Self::MonitorEnter { .. } | Self::Grow { .. } | Self::Reshape { .. }
        )
    }

    /// True when the displayed GPU surface matches the destination geometry closely
    /// enough that an aligned 16 ms crossfade will NOT ghost or double-render text.
    pub fn allows_aligned_crossfade(self, has_validated_gpu_surface: bool) -> bool {
        has_validated_gpu_surface
            || matches!(
                self,
                Self::MonitorEnter { cached_dest: true }
                    | Self::Grow {
                        cached_dest: true,
                        ..
                    }
                    | Self::Reshape { cached_dest: true }
            )
    }
}

/// Result of verifying native HWND alignment before retiring a compositor node.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum NativeAlignment {
    /// Native extended frame bounds match the target within <= 2 px.
    Aligned { raw_pad_left: i32, raw_pad_top: i32 },
    /// Native bounds have not settled onto `expected_rect` yet.
    NotSettled { observed: Rect },
    /// Window disappeared or became inaccessible (release immediately to avoid stuck overlay).
    Unavailable,
}

/// Checks native Win32 frame alignment against the expected target rectangle.
pub fn check_native_alignment(
    observed_extended: Option<Rect>,
    observed_raw: Option<Rect>,
    expected_rect: Rect,
) -> NativeAlignment {
    let Some(ext) = observed_extended else {
        return NativeAlignment::Unavailable;
    };
    if ext.is_empty() {
        return NativeAlignment::Unavailable;
    }
    let aligned = ext.left().abs_diff(expected_rect.left()) <= HANDOFF_BOUNDS_TOLERANCE_PX
        && ext.top().abs_diff(expected_rect.top()) <= HANDOFF_BOUNDS_TOLERANCE_PX
        && ext.right().abs_diff(expected_rect.right()) <= HANDOFF_BOUNDS_TOLERANCE_PX
        && ext.bottom().abs_diff(expected_rect.bottom()) <= HANDOFF_BOUNDS_TOLERANCE_PX;
    if aligned {
        let (pad_l, pad_t) = match observed_raw {
            Some(raw) => ((ext.x - raw.x).max(0), (ext.y - raw.y).max(0)),
            None => (0, 0),
        };
        NativeAlignment::Aligned {
            raw_pad_left: pad_l,
            raw_pad_top: pad_t,
        }
    } else {
        NativeAlignment::NotSettled { observed: ext }
    }
}

/// Per-tile timing plan governing WGC probing, post-slide wait, and handoff crossfade.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct HandoffPlan {
    pub probe_not_before_ns: u64,
    pub slide_end_ns: u64,
    pub hard_deadline_ns: u64,
    pub present_grace_ns: u64,
    pub handoff_fade_ns: u64,
    pub wait_reason: Option<WaitReason>,
    pub is_reversed_growth: bool,
}

impl HandoffPlan {
    /// Builds a deterministic handoff schedule combining geometry shape, display
    /// refresh period, and adaptive per-app repaint ceiling (`adaptive_extra_ns`).
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        shape: TileTransitionShape,
        start_ns: u64,
        duration_ns: u64,
        frame_period_ns: u64,
        from: Rect,
        to: Rect,
        is_monitor_transfer: bool,
        is_reversed_growth: bool,
        adaptive_extra_ns: u64,
    ) -> Self {
        let slide_end_ns = start_ns.saturating_add(duration_ns);
        let present_grace_ns = frame_period_ns.clamp(8 * NS_PER_MS, 17 * NS_PER_MS);
        let large_reflow = to.width.abs_diff(from.width) > LARGE_REFLOW_DELTA_PX as u32
            || to.height.abs_diff(from.height) > LARGE_REFLOW_DELTA_PX as u32;

        match shape {
            TileTransitionShape::ConstantSize
            | TileTransitionShape::PopIn
            | TileTransitionShape::PopOut
            | TileTransitionShape::MonitorLeave
            | TileTransitionShape::Shrink => Self {
                probe_not_before_ns: 0,
                slide_end_ns,
                hard_deadline_ns: slide_end_ns,
                present_grace_ns: 0,
                handoff_fade_ns: 0,
                wait_reason: None,
                is_reversed_growth: false,
            },
            TileTransitionShape::Grow {
                is_divider: true, ..
            } => {
                let extra = adaptive_extra_ns.clamp(BASE_REPAINT_LIMIT_NS, 340 * NS_PER_MS);
                Self {
                    probe_not_before_ns: 0,
                    slide_end_ns,
                    hard_deadline_ns: slide_end_ns.saturating_add(extra),
                    present_grace_ns,
                    handoff_fade_ns: 0,
                    wait_reason: Some(WaitReason::DividerRepaint),
                    is_reversed_growth: false,
                }
            }
            TileTransitionShape::Grow { cached_dest, .. } => {
                if is_reversed_growth {
                    let extra = adaptive_extra_ns.clamp(220 * NS_PER_MS, REVERSAL_MAX_EXTRA_NS);
                    Self {
                        probe_not_before_ns: 0,
                        slide_end_ns,
                        hard_deadline_ns: slide_end_ns.saturating_add(extra),
                        present_grace_ns: present_grace_ns.max(16 * NS_PER_MS),
                        handoff_fade_ns: if cached_dest { ALIGNED_CROSSFADE_NS } else { 0 },
                        wait_reason: Some(WaitReason::ReversalStability),
                        is_reversed_growth: true,
                    }
                } else {
                    let base = if is_monitor_transfer || large_reflow {
                        let reflow_floor = LARGE_REFLOW_MIN_BUDGET_NS
                            .max(adaptive_extra_ns.saturating_add(160 * NS_PER_MS))
                            .min(720 * NS_PER_MS);
                        slide_end_ns
                            .saturating_add(BASE_TRANSFER_EXTRA_NS.max(adaptive_extra_ns))
                            .max(start_ns.saturating_add(reflow_floor))
                    } else {
                        slide_end_ns.saturating_add(
                            BASE_REPAINT_LIMIT_NS.max(adaptive_extra_ns.min(240 * NS_PER_MS)),
                        )
                    };
                    Self {
                        probe_not_before_ns: 0,
                        slide_end_ns,
                        hard_deadline_ns: base,
                        present_grace_ns,
                        handoff_fade_ns: if cached_dest { ALIGNED_CROSSFADE_NS } else { 0 },
                        wait_reason: Some(WaitReason::ExposedRegionPaint),
                        is_reversed_growth: false,
                    }
                }
            }
            TileTransitionShape::Reshape { cached_dest } => {
                let hard = slide_end_ns
                    .saturating_add(BASE_TRANSFER_EXTRA_NS.max(adaptive_extra_ns))
                    .max(start_ns.saturating_add(LARGE_REFLOW_MIN_BUDGET_NS));
                Self {
                    probe_not_before_ns: 0,
                    slide_end_ns,
                    hard_deadline_ns: hard,
                    present_grace_ns,
                    handoff_fade_ns: if cached_dest { ALIGNED_CROSSFADE_NS } else { 0 },
                    wait_reason: Some(WaitReason::ExposedRegionPaint),
                    is_reversed_growth,
                }
            }
            TileTransitionShape::MonitorEnter { cached_dest } => {
                let extra = if is_reversed_growth {
                    adaptive_extra_ns.clamp(240 * NS_PER_MS, REVERSAL_MAX_EXTRA_NS)
                } else {
                    BASE_TRANSFER_EXTRA_NS.max(adaptive_extra_ns)
                };
                let probe_delay = if cached_dest {
                    ENTER_PROBE_DELAY_NS
                } else {
                    COLD_ENTER_MIN_HOLD_NS
                };
                Self {
                    probe_not_before_ns: start_ns.saturating_add(probe_delay.min(duration_ns)),
                    slide_end_ns,
                    hard_deadline_ns: slide_end_ns.saturating_add(extra),
                    present_grace_ns: present_grace_ns.max(16 * NS_PER_MS),
                    handoff_fade_ns: if cached_dest { ALIGNED_CROSSFADE_NS } else { 0 },
                    wait_reason: Some(WaitReason::DpiTransferSettle),
                    is_reversed_growth,
                }
            }
        }
    }

    /// Computes the exact release timestamp when a validated frame was captured at `frame_ns`.
    /// A reversal can confirm an older capture while a newer resize is still in
    /// flight. Leave time for presentation and the next capture to revoke it.
    pub fn release_time_for_frame(&self, now_ns: u64, frame_ns: Option<u64>) -> u64 {
        let observed = frame_ns.unwrap_or(now_ns).min(now_ns);
        let presented = if self.is_reversed_growth {
            now_ns.saturating_add(self.present_grace_ns.saturating_mul(2))
        } else {
            observed.saturating_add(self.present_grace_ns)
        };
        presented.max(self.slide_end_ns).min(self.hard_deadline_ns)
    }

    /// Computes the earliest safe overlay retirement timestamp when committing an optional
    /// Layer 4 visual blend (`blend_ns`) at `now_ns`.
    ///
    /// - When `blend_ns == 0` (direct pixel-aligned cut), native settle timing (`frame_ns`)
    ///   governs eligibility so already-settled apps reveal immediately with zero extra wait.
    /// - When `blend_ns > 0`, guarantees the newly submitted DirectComposition visual blend
    ///   actually completes presentation (`now_ns + blend_ns + present_grace_ns`) instead of
    ///   allowing an older capture timestamp to hide the stage in the same pass!
    pub fn release_time_with_visual_commit(
        &self,
        now_ns: u64,
        frame_ns: Option<u64>,
        blend_ns: u64,
    ) -> u64 {
        let native_ready = self.release_time_for_frame(now_ns, frame_ns);
        if blend_ns == 0 {
            native_ready
        } else {
            let visual_done = now_ns
                .saturating_add(blend_ns)
                .saturating_add(self.present_grace_ns);
            native_ready.max(visual_done)
        }
    }

    /// Selects the handoff fade duration for retiring the compositor stage.
    ///
    /// Because `MonitorStage` holds an opaque stationary wallpaper visual behind
    /// `tiles_layer`, fading `node.group` opacity from `1.0 -> 0.0` would flash desktop
    /// wallpaper for 16 ms instead of crossfading to the native window. Smooth visual
    /// crossfading happens inside `node.group` (Layer 4 `validated_visual` fading in
    /// over `source_layer` before stage hide), followed by a clean 0 ms atomic stage cut
    /// once native bounds and validated content are pixel-aligned.
    pub fn fade_duration_ns(
        &self,
        _shape: TileTransitionShape,
        _has_validated_gpu_surface: bool,
        _reason: HandoffReason,
    ) -> u64 {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_classification_distinguishes_grow_shrink_reshape_and_constant() {
        let col = Rect::new(119, 32, 1354, 1736);
        let full = Rect::new(119, 32, 2729, 1736);
        let row = Rect::new(119, 32, 2729, 858);

        assert_eq!(
            TileTransitionShape::classify(col, full, false, false, false, false, false, false),
            TileTransitionShape::Grow {
                cached_dest: false,
                is_divider: false,
            }
        );
        assert_eq!(
            TileTransitionShape::classify(full, col, false, false, false, false, false, false),
            TileTransitionShape::Shrink
        );
        assert_eq!(
            TileTransitionShape::classify(col, row, false, false, false, false, false, true),
            TileTransitionShape::Reshape { cached_dest: true }
        );
        assert_eq!(
            TileTransitionShape::classify(col, col, false, false, false, false, false, false),
            TileTransitionShape::ConstantSize
        );
        assert_eq!(
            TileTransitionShape::classify(col, row, false, false, true, true, false, true),
            TileTransitionShape::PopOut
        );
        assert_eq!(
            TileTransitionShape::classify(col, row, false, false, true, false, false, true),
            TileTransitionShape::PopIn
        );
    }

    #[test]
    fn cached_growth_retires_the_stage_atomically_even_when_aligned() {
        let shape = TileTransitionShape::Grow {
            cached_dest: true,
            is_divider: false,
        };
        let plan = HandoffPlan::build(
            shape,
            0,
            180 * NS_PER_MS,
            8_333_333,
            Rect::new(0, 0, 64, 64),
            Rect::new(0, 0, 128, 64),
            false,
            false,
            0,
        );
        assert_eq!(
            plan.fade_duration_ns(shape, true, HandoffReason::ValidatedFrame),
            0
        );
    }

    #[test]
    fn popout_plan_uses_the_slide_deadline_without_wait_or_fade() {
        let from = Rect::new(119, 32, 1354, 1736);
        let to = crate::timeline::Pose::exit_popout(from).rect;
        let plan = HandoffPlan::build(
            TileTransitionShape::PopOut,
            0,
            260 * NS_PER_MS,
            8_333_333,
            from,
            to,
            false,
            false,
            480 * NS_PER_MS,
        );
        assert_eq!(plan.probe_not_before_ns, 0);
        assert_eq!(plan.slide_end_ns, 260 * NS_PER_MS);
        assert_eq!(plan.hard_deadline_ns, plan.slide_end_ns);
        assert_eq!(plan.present_grace_ns, 0);
        assert_eq!(plan.handoff_fade_ns, 0);
        assert_eq!(plan.wait_reason, None);
        assert!(!plan.is_reversed_growth);
        assert!(!TileTransitionShape::PopOut.exposes_new_pixels());
        assert!(!TileTransitionShape::PopOut.allows_aligned_crossfade(false));
    }

    #[test]
    fn early_validated_frame_releases_right_at_slide_end_with_zero_extra_delay() {
        let col = Rect::new(119, 32, 1354, 1736);
        let full = Rect::new(119, 32, 2729, 1736);
        let plan = HandoffPlan::build(
            TileTransitionShape::Grow {
                cached_dest: false,
                is_divider: true,
            },
            0,
            95 * NS_PER_MS,
            8_333_333,
            col,
            full,
            false,
            false,
            120 * NS_PER_MS,
        );
        // Frame painted at 45 ms -> releases right at 95 ms (slide_end_ns)!
        assert_eq!(
            plan.release_time_for_frame(48 * NS_PER_MS, Some(45 * NS_PER_MS)),
            95 * NS_PER_MS
        );
        // Late frame painted at 130 ms -> releases at 130 ms + 8.33 ms = 138.33 ms.
        assert_eq!(
            plan.release_time_for_frame(132 * NS_PER_MS, Some(130 * NS_PER_MS)),
            130 * NS_PER_MS + 8_333_333
        );
    }

    #[test]
    fn reversed_growth_keeps_monitoring_after_a_late_confirmation() {
        let plan = HandoffPlan::build(
            TileTransitionShape::Grow {
                cached_dest: true,
                is_divider: false,
            },
            0,
            320 * NS_PER_MS,
            8_333_333,
            Rect::new(1494, 32, 1354, 1736),
            Rect::new(119, 32, 2729, 1736),
            true,
            true,
            480 * NS_PER_MS,
        );
        // A delayed validation must not consume the entire presentation grace.
        let confirmed = 484 * NS_PER_MS;
        let release = plan.release_time_with_visual_commit(confirmed, Some(336 * NS_PER_MS), 0);
        assert_eq!(release, confirmed + plan.present_grace_ns * 2);
        assert_eq!(
            plan.release_time_for_frame(plan.hard_deadline_ns - 1, Some(confirmed)),
            plan.hard_deadline_ns
        );
        assert_eq!(
            plan.release_time_for_frame(120 * NS_PER_MS, Some(100 * NS_PER_MS)),
            plan.slide_end_ns
        );
    }

    #[test]
    fn alignment_verification_rejects_unsettled_bounds_and_computes_border_padding() {
        let target = Rect::new(119, 32, 2729, 1736);
        let raw = Rect::new(109, 32, 2749, 1746);
        assert_eq!(
            check_native_alignment(Some(target), Some(raw), target),
            NativeAlignment::Aligned {
                raw_pad_left: 10,
                raw_pad_top: 0,
            }
        );
        let stale = Rect::new(1494, 32, 1354, 1736);
        assert_eq!(
            check_native_alignment(Some(stale), Some(raw), target),
            NativeAlignment::NotSettled { observed: stale }
        );
        assert_eq!(
            check_native_alignment(None, None, target),
            NativeAlignment::Unavailable
        );
        // Edge-by-edge tolerance: x=+2 and width=+2 puts right edge 4 px past target.
        let box_target = Rect::new(100, 100, 800, 600);
        assert!(matches!(
            check_native_alignment(Some(Rect::new(102, 100, 802, 600)), None, box_target),
            NativeAlignment::NotSettled { .. }
        ));
        assert!(matches!(
            check_native_alignment(Some(Rect::new(102, 100, 800, 600)), None, box_target),
            NativeAlignment::Aligned { .. }
        ));
    }

    #[test]
    fn visual_blend_commit_never_retires_in_same_pass_as_stale_capture_timestamp() {
        // Reproduces Issue E from electron-ba399a7:
        // MonitorEnter slide_end = 320 ms, frame captured at 370 ms, processed at 440 ms.
        let src = Rect::new(0, 0, 1000, 1800);
        let dst = Rect::new(119, 32, 1354, 1736);
        let plan = HandoffPlan::build(
            TileTransitionShape::MonitorEnter { cached_dest: false },
            0,
            320 * NS_PER_MS,
            8_333_333,
            src,
            dst,
            true,
            false,
            520 * NS_PER_MS,
        );
        let now_ns = 440 * NS_PER_MS;
        let frame_ns = Some(370 * NS_PER_MS);

        // Direct aligned cut (blend_ns = 0) may retire immediately at 440 ms (386 <= 440).
        let direct_release = plan.release_time_with_visual_commit(now_ns, frame_ns, 0);
        assert_eq!(direct_release, 386 * NS_PER_MS);
        assert!(now_ns >= direct_release);

        // A 32 ms visual blend committed at 440 ms MUST NOT retire at 440 ms!
        let blend_release = plan.release_time_with_visual_commit(now_ns, frame_ns, 32 * NS_PER_MS);
        assert_eq!(blend_release, (440 + 32 + 16) * NS_PER_MS);
        assert!(blend_release > now_ns);
    }
}
