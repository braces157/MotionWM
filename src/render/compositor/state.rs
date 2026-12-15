//! Explicit per-window compositor lifecycle state machine.
//!
//! Replaces scattered boolean flags and ad-hoc phase checks with a single
//! deterministic state reducer covering every transition lifecycle event,
//! interruption, retarget, window destruction, and graphics recovery path.

use crate::timeline::Pose;

/// Why a window node is waiting for its native application surface after motion ends.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum WaitReason {
    /// Fresh expansion or layout reshape waiting for newly exposed pixels to paint.
    ExposedRegionPaint,
    /// Cross-monitor DPI transfer waiting for `WM_DPICHANGED` layout and paint settle.
    DpiTransferSettle,
    /// Rapid reversal guarding against delayed intermediate narrow/blank frames.
    ReversalStability,
    /// Divider adjustment waiting for expanding pane repaint confirmation.
    DividerRepaint,
}

/// Why a window node initiated its handoff back to the native Win32 window.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum HandoffReason {
    /// GPU validator confirmed complete painted pixels at matching bounds and DPI.
    ValidatedFrame,
    /// Shrink or pure translation finished its compositor motion deadline.
    MotionCompleted,
    /// Static application produced no further frames after a valid painted candidate.
    StaticQuiescence,
    /// WGC capture was unavailable; native bounds + WM_NULL settled without pixel validation.
    BoundsFallback,
    /// Bounded safety ceiling expired (hung, DRM-protected, or unsupported capture).
    BoundedTimeout,
}

/// Why a window node entered recovery cleanup.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum RecoveryReason {
    WindowDestroyed,
    WindowMinimized,
    CaptureUnavailable,
    DeviceLost,
    DisplayChanged,
    EmergencyStop,
}

/// Explicit compositor lifecycle state for a single window node.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub enum WindowCompositorState {
    /// Native application window is directly visible; no active compositor work.
    #[default]
    Idle,
    /// Acquiring/binding valid textures, geometry, clips, and z-order before native resize.
    Preparing { generation: u64, started_ns: u64 },
    /// GPU visual representation is actively animating on the DirectComposition clock.
    Compositing {
        generation: u64,
        started_ns: u64,
        deadline_ns: u64,
        validated_reason: Option<HandoffReason>,
    },
    /// Motion reached its deadline; holding complete visual coverage until native paint settles.
    WaitingForNativeFrame {
        generation: u64,
        slide_end_ns: u64,
        hard_deadline_ns: u64,
        reason: WaitReason,
    },
    /// Compositor-synchronized cut or aligned crossfade revealing the native application.
    Handoff {
        generation: u64,
        started_ns: u64,
        fade_ns: u64,
        reason: HandoffReason,
    },
    /// Superseded generation preserving its exact visual pose for seamless retargeting.
    Cancelled {
        generation: u64,
        preserved_pose: Pose,
    },
    /// Cleaning up abandoned compositor state and ensuring native visibility is restored.
    Recovering { reason: RecoveryReason },
}

/// Events driving [`WindowStateMachine`] transitions.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum NodeEvent {
    BeginPrepare {
        generation: u64,
        now_ns: u64,
    },
    CommitMotion {
        generation: u64,
        started_ns: u64,
        deadline_ns: u64,
    },
    FrameValidated {
        generation: u64,
        now_ns: u64,
        fade_ns: u64,
        reason: HandoffReason,
    },
    /// Revokes provisional frame readiness when a newer incomplete/invalidating frame
    /// arrives before native handoff commits, preserving compositor protection.
    RevokeReadiness {
        generation: u64,
    },
    /// Extends the active `WaitingForNativeFrame` hard deadline just enough to let an
    /// already-validated Layer 4 visual blend finish presenting before stage retirement.
    ExtendWaitDeadline {
        generation: u64,
        min_deadline_ns: u64,
    },
    MotionDeadlineReached {
        generation: u64,
        now_ns: u64,
        wait_if_unready: Option<(u64, WaitReason)>,
        handoff_fade_ns: u64,
    },
    Tick {
        now_ns: u64,
        timeout_fade_ns: u64,
    },
    Retarget {
        new_generation: u64,
        now_ns: u64,
        current_pose: Pose,
    },
    Recover {
        reason: RecoveryReason,
    },
    RecoveryComplete,
}

/// Side-effect instruction emitted by [`WindowStateMachine::apply`].
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum NodeAction {
    None,
    IgnoredStaleGeneration,
    StartPreparing {
        generation: u64,
    },
    StartCompositing {
        generation: u64,
    },
    EnterWait {
        generation: u64,
        reason: WaitReason,
        hard_deadline_ns: u64,
    },
    BeginHandoff {
        generation: u64,
        started_ns: u64,
        fade_ns: u64,
        reason: HandoffReason,
    },
    RevealNativeAndIdle {
        generation: u64,
        reason: HandoffReason,
    },
    Retargeted {
        previous_generation: u64,
        new_generation: u64,
        preserved_pose: Pose,
    },
    BeginRecovery {
        reason: RecoveryReason,
    },
    RecoveredToIdle,
}

/// Per-window state machine enforcing generation monotonicity and safe recovery.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct WindowStateMachine {
    state: WindowCompositorState,
    last_generation: u64,
    interrupted_count: u32,
}

impl WindowStateMachine {
    pub const fn new() -> Self {
        Self {
            state: WindowCompositorState::Idle,
            last_generation: 0,
            interrupted_count: 0,
        }
    }

    pub const fn state(&self) -> WindowCompositorState {
        self.state
    }

    pub const fn generation(&self) -> u64 {
        self.last_generation
    }

    pub const fn interrupted_count(&self) -> u32 {
        self.interrupted_count
    }

    pub const fn is_active(&self) -> bool {
        !matches!(self.state, WindowCompositorState::Idle)
    }

    pub const fn is_holding_post_slide(&self) -> bool {
        matches!(
            self.state,
            WindowCompositorState::WaitingForNativeFrame { .. }
                | WindowCompositorState::Handoff { .. }
        )
    }

    /// Re-arms `WaitingForNativeFrame` when a sibling kept the monitor stage covering this
    /// node after it became eligible to retire, and pre-handoff monitoring subsequently
    /// revoked readiness before native visibility was released.
    pub fn rearm_wait_after_revoke(
        &mut self,
        generation: u64,
        slide_end_ns: u64,
        hard_deadline_ns: u64,
        reason: WaitReason,
    ) -> bool {
        if generation != self.last_generation {
            return false;
        }
        if matches!(
            self.state,
            WindowCompositorState::Idle | WindowCompositorState::Handoff { .. }
        ) {
            self.state = WindowCompositorState::WaitingForNativeFrame {
                generation,
                slide_end_ns,
                hard_deadline_ns,
                reason,
            };
            true
        } else {
            false
        }
    }

    /// Applies one event deterministically and returns the required compositor action.
    pub fn apply(&mut self, event: NodeEvent) -> NodeAction {
        match event {
            NodeEvent::Recover { reason } => {
                self.state = WindowCompositorState::Recovering { reason };
                NodeAction::BeginRecovery { reason }
            }
            NodeEvent::RecoveryComplete => {
                if matches!(self.state, WindowCompositorState::Recovering { .. }) {
                    self.state = WindowCompositorState::Idle;
                    NodeAction::RecoveredToIdle
                } else {
                    NodeAction::None
                }
            }
            NodeEvent::BeginPrepare { generation, now_ns } => {
                if generation < self.last_generation {
                    return NodeAction::IgnoredStaleGeneration;
                }
                self.last_generation = generation;
                self.state = WindowCompositorState::Preparing {
                    generation,
                    started_ns: now_ns,
                };
                NodeAction::StartPreparing { generation }
            }
            NodeEvent::Retarget {
                new_generation,
                now_ns,
                current_pose,
            } => {
                if new_generation <= self.last_generation {
                    return NodeAction::IgnoredStaleGeneration;
                }
                let prev = self.last_generation;
                if !matches!(self.state, WindowCompositorState::Idle) {
                    self.interrupted_count = self.interrupted_count.saturating_add(1);
                }
                // Pass through Cancelled conceptually while preserving exact pose,
                // then immediately prepare the replacement generation.
                self.state = WindowCompositorState::Cancelled {
                    generation: prev,
                    preserved_pose: current_pose,
                };
                self.last_generation = new_generation;
                self.state = WindowCompositorState::Preparing {
                    generation: new_generation,
                    started_ns: now_ns,
                };
                NodeAction::Retargeted {
                    previous_generation: prev,
                    new_generation,
                    preserved_pose: current_pose,
                }
            }
            NodeEvent::CommitMotion {
                generation,
                started_ns,
                deadline_ns,
            } => match self.state {
                WindowCompositorState::Preparing {
                    generation: cur, ..
                } if cur == generation => {
                    self.state = WindowCompositorState::Compositing {
                        generation,
                        started_ns,
                        deadline_ns,
                        validated_reason: None,
                    };
                    NodeAction::StartCompositing { generation }
                }
                _ => NodeAction::IgnoredStaleGeneration,
            },
            NodeEvent::FrameValidated {
                generation,
                now_ns,
                fade_ns,
                reason,
            } => match self.state {
                WindowCompositorState::Compositing {
                    generation: cur,
                    started_ns,
                    deadline_ns,
                    ..
                } if cur == generation => {
                    self.state = WindowCompositorState::Compositing {
                        generation,
                        started_ns,
                        deadline_ns,
                        validated_reason: Some(reason),
                    };
                    NodeAction::None
                }
                WindowCompositorState::WaitingForNativeFrame {
                    generation: cur, ..
                } if cur == generation => self.enter_handoff(generation, now_ns, fade_ns, reason),
                _ => NodeAction::IgnoredStaleGeneration,
            },
            NodeEvent::RevokeReadiness { generation } => match self.state {
                WindowCompositorState::Compositing {
                    generation: cur,
                    started_ns,
                    deadline_ns,
                    ..
                } if cur == generation => {
                    self.state = WindowCompositorState::Compositing {
                        generation,
                        started_ns,
                        deadline_ns,
                        validated_reason: None,
                    };
                    NodeAction::None
                }
                WindowCompositorState::WaitingForNativeFrame {
                    generation: cur, ..
                } if cur == generation => NodeAction::None,
                _ => NodeAction::IgnoredStaleGeneration,
            },
            NodeEvent::ExtendWaitDeadline {
                generation,
                min_deadline_ns,
            } => match self.state {
                WindowCompositorState::WaitingForNativeFrame {
                    generation: cur,
                    slide_end_ns,
                    hard_deadline_ns,
                    reason,
                } if cur == generation => {
                    // Cap extension at +64 ms beyond the existing deadline so a blend
                    // grace extension can never create an unbounded hold.
                    let capped = min_deadline_ns.min(hard_deadline_ns.saturating_add(64_000_000));
                    if capped > hard_deadline_ns {
                        self.state = WindowCompositorState::WaitingForNativeFrame {
                            generation,
                            slide_end_ns,
                            hard_deadline_ns: capped,
                            reason,
                        };
                    }
                    NodeAction::None
                }
                _ => NodeAction::IgnoredStaleGeneration,
            },
            NodeEvent::MotionDeadlineReached {
                generation,
                now_ns,
                wait_if_unready,
                handoff_fade_ns,
            } => match self.state {
                WindowCompositorState::Compositing {
                    generation: cur,
                    deadline_ns,
                    validated_reason,
                    ..
                } if cur == generation => {
                    if let Some(reason) = validated_reason {
                        self.enter_handoff(generation, now_ns, handoff_fade_ns, reason)
                    } else if let Some((hard_deadline_ns, reason)) = wait_if_unready {
                        if now_ns >= hard_deadline_ns {
                            self.enter_handoff(
                                generation,
                                now_ns,
                                handoff_fade_ns,
                                HandoffReason::BoundedTimeout,
                            )
                        } else {
                            self.state = WindowCompositorState::WaitingForNativeFrame {
                                generation,
                                slide_end_ns: deadline_ns,
                                hard_deadline_ns,
                                reason,
                            };
                            NodeAction::EnterWait {
                                generation,
                                reason,
                                hard_deadline_ns,
                            }
                        }
                    } else {
                        self.enter_handoff(
                            generation,
                            now_ns,
                            handoff_fade_ns,
                            HandoffReason::MotionCompleted,
                        )
                    }
                }
                _ => NodeAction::IgnoredStaleGeneration,
            },
            NodeEvent::Tick {
                now_ns,
                timeout_fade_ns,
            } => match self.state {
                WindowCompositorState::WaitingForNativeFrame {
                    generation,
                    hard_deadline_ns,
                    ..
                } if now_ns >= hard_deadline_ns => self.enter_handoff(
                    generation,
                    now_ns,
                    timeout_fade_ns,
                    HandoffReason::BoundedTimeout,
                ),
                WindowCompositorState::Handoff {
                    generation,
                    started_ns,
                    fade_ns,
                    reason,
                } if now_ns >= started_ns.saturating_add(fade_ns) => {
                    self.state = WindowCompositorState::Idle;
                    NodeAction::RevealNativeAndIdle { generation, reason }
                }
                _ => NodeAction::None,
            },
        }
    }

    fn enter_handoff(
        &mut self,
        generation: u64,
        started_ns: u64,
        fade_ns: u64,
        reason: HandoffReason,
    ) -> NodeAction {
        if fade_ns == 0 {
            self.state = WindowCompositorState::Idle;
            NodeAction::RevealNativeAndIdle { generation, reason }
        } else {
            self.state = WindowCompositorState::Handoff {
                generation,
                started_ns,
                fade_ns,
                reason,
            };
            NodeAction::BeginHandoff {
                generation,
                started_ns,
                fade_ns,
                reason,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Rect;

    #[test]
    fn normal_lifecycle_transitions_cleanly_through_wait_and_handoff() {
        let mut sm = WindowStateMachine::new();
        assert_eq!(sm.state(), WindowCompositorState::Idle);
        assert!(!sm.is_active());

        assert_eq!(
            sm.apply(NodeEvent::BeginPrepare {
                generation: 1,
                now_ns: 0
            }),
            NodeAction::StartPreparing { generation: 1 }
        );
        assert_eq!(
            sm.apply(NodeEvent::CommitMotion {
                generation: 1,
                started_ns: 0,
                deadline_ns: 320_000_000,
            }),
            NodeAction::StartCompositing { generation: 1 }
        );

        // Motion finishes before frame is validated -> WaitingForNativeFrame
        assert_eq!(
            sm.apply(NodeEvent::MotionDeadlineReached {
                generation: 1,
                now_ns: 320_000_000,
                wait_if_unready: Some((600_000_000, WaitReason::DpiTransferSettle)),
                handoff_fade_ns: 16_000_000,
            }),
            NodeAction::EnterWait {
                generation: 1,
                reason: WaitReason::DpiTransferSettle,
                hard_deadline_ns: 600_000_000,
            }
        );
        assert!(sm.is_holding_post_slide());

        // Stale generation callback is strictly ignored
        assert_eq!(
            sm.apply(NodeEvent::FrameValidated {
                generation: 0,
                now_ns: 350_000_000,
                fade_ns: 16_000_000,
                reason: HandoffReason::ValidatedFrame,
            }),
            NodeAction::IgnoredStaleGeneration
        );
        assert!(sm.is_holding_post_slide());

        // Matching generation validates -> Handoff with 16ms fade -> Idle on tick
        assert_eq!(
            sm.apply(NodeEvent::FrameValidated {
                generation: 1,
                now_ns: 380_000_000,
                fade_ns: 16_000_000,
                reason: HandoffReason::ValidatedFrame,
            }),
            NodeAction::BeginHandoff {
                generation: 1,
                started_ns: 380_000_000,
                fade_ns: 16_000_000,
                reason: HandoffReason::ValidatedFrame,
            }
        );
        assert_eq!(
            sm.apply(NodeEvent::Tick {
                now_ns: 395_999_999,
                timeout_fade_ns: 0,
            }),
            NodeAction::None
        );
        assert_eq!(
            sm.apply(NodeEvent::Tick {
                now_ns: 396_000_000,
                timeout_fade_ns: 0,
            }),
            NodeAction::RevealNativeAndIdle {
                generation: 1,
                reason: HandoffReason::ValidatedFrame,
            }
        );
        assert_eq!(sm.state(), WindowCompositorState::Idle);
    }

    #[test]
    fn early_validation_releases_immediately_at_motion_deadline() {
        let mut sm = WindowStateMachine::new();
        sm.apply(NodeEvent::BeginPrepare {
            generation: 5,
            now_ns: 0,
        });
        sm.apply(NodeEvent::CommitMotion {
            generation: 5,
            started_ns: 0,
            deadline_ns: 95_000_000,
        });
        // Frame validates at 42ms during animation
        assert_eq!(
            sm.apply(NodeEvent::FrameValidated {
                generation: 5,
                now_ns: 42_000_000,
                fade_ns: 0,
                reason: HandoffReason::ValidatedFrame,
            }),
            NodeAction::None
        );
        // At deadline (95ms), reveals immediately with zero post-slide hold!
        assert_eq!(
            sm.apply(NodeEvent::MotionDeadlineReached {
                generation: 5,
                now_ns: 95_000_000,
                wait_if_unready: Some((215_000_000, WaitReason::DividerRepaint)),
                handoff_fade_ns: 0,
            }),
            NodeAction::RevealNativeAndIdle {
                generation: 5,
                reason: HandoffReason::ValidatedFrame,
            }
        );
        assert_eq!(sm.state(), WindowCompositorState::Idle);
    }

    #[test]
    fn retarget_preserves_pose_increments_interrupt_count_and_rejects_old_gen() {
        let mut sm = WindowStateMachine::new();
        let mid_pose = Pose::opaque(Rect::new(400, 32, 1800, 1736));
        sm.apply(NodeEvent::BeginPrepare {
            generation: 10,
            now_ns: 0,
        });
        sm.apply(NodeEvent::CommitMotion {
            generation: 10,
            started_ns: 0,
            deadline_ns: 320_000_000,
        });
        assert_eq!(
            sm.apply(NodeEvent::Retarget {
                new_generation: 11,
                now_ns: 110_000_000,
                current_pose: mid_pose,
            }),
            NodeAction::Retargeted {
                previous_generation: 10,
                new_generation: 11,
                preserved_pose: mid_pose,
            }
        );
        assert_eq!(sm.interrupted_count(), 1);
        assert_eq!(sm.generation(), 11);

        // Stale gen 10 completion cannot disturb gen 11
        assert_eq!(
            sm.apply(NodeEvent::MotionDeadlineReached {
                generation: 10,
                now_ns: 320_000_000,
                wait_if_unready: None,
                handoff_fade_ns: 0,
            }),
            NodeAction::IgnoredStaleGeneration
        );
    }

    #[test]
    fn recovery_and_timeout_always_terminate_safely() {
        let mut sm = WindowStateMachine::new();
        sm.apply(NodeEvent::BeginPrepare {
            generation: 1,
            now_ns: 0,
        });
        sm.apply(NodeEvent::CommitMotion {
            generation: 1,
            started_ns: 0,
            deadline_ns: 180_000_000,
        });
        sm.apply(NodeEvent::MotionDeadlineReached {
            generation: 1,
            now_ns: 180_000_000,
            wait_if_unready: Some((580_000_000, WaitReason::ExposedRegionPaint)),
            handoff_fade_ns: 0,
        });
        // Bounded timeout cleanly releases to native
        assert_eq!(
            sm.apply(NodeEvent::Tick {
                now_ns: 580_000_000,
                timeout_fade_ns: 0,
            }),
            NodeAction::RevealNativeAndIdle {
                generation: 1,
                reason: HandoffReason::BoundedTimeout,
            }
        );
        // Recovery from device loss or window close always returns to Idle
        sm.apply(NodeEvent::BeginPrepare {
            generation: 2,
            now_ns: 600_000_000,
        });
        assert_eq!(
            sm.apply(NodeEvent::Recover {
                reason: RecoveryReason::DeviceLost,
            }),
            NodeAction::BeginRecovery {
                reason: RecoveryReason::DeviceLost,
            }
        );
        assert_eq!(
            sm.apply(NodeEvent::RecoveryComplete),
            NodeAction::RecoveredToIdle
        );
        assert_eq!(sm.state(), WindowCompositorState::Idle);
    }

    #[test]
    fn early_bounds_fallback_preserves_reason_at_motion_deadline() {
        let mut sm = WindowStateMachine::new();
        sm.apply(NodeEvent::BeginPrepare {
            generation: 7,
            now_ns: 0,
        });
        sm.apply(NodeEvent::CommitMotion {
            generation: 7,
            started_ns: 0,
            deadline_ns: 95_000_000,
        });
        assert_eq!(
            sm.apply(NodeEvent::FrameValidated {
                generation: 7,
                now_ns: 40_000_000,
                fade_ns: 0,
                reason: HandoffReason::BoundsFallback,
            }),
            NodeAction::None
        );
        assert_eq!(
            sm.apply(NodeEvent::MotionDeadlineReached {
                generation: 7,
                now_ns: 95_000_000,
                wait_if_unready: Some((215_000_000, WaitReason::DividerRepaint)),
                handoff_fade_ns: 0,
            }),
            NodeAction::RevealNativeAndIdle {
                generation: 7,
                reason: HandoffReason::BoundsFallback,
            }
        );
    }

    #[test]
    fn revoked_readiness_holds_at_motion_deadline_and_extend_wait_preserves_blend() {
        let mut sm = WindowStateMachine::new();
        sm.apply(NodeEvent::BeginPrepare {
            generation: 12,
            now_ns: 0,
        });
        sm.apply(NodeEvent::CommitMotion {
            generation: 12,
            started_ns: 0,
            deadline_ns: 220_000_000,
        });
        // Provisional validation arrives during motion...
        sm.apply(NodeEvent::FrameValidated {
            generation: 12,
            now_ns: 150_000_000,
            fade_ns: 0,
            reason: HandoffReason::ValidatedFrame,
        });
        // ...then a newer incomplete Electron frame arrives and revokes readiness!
        assert_eq!(
            sm.apply(NodeEvent::RevokeReadiness { generation: 11 }),
            NodeAction::IgnoredStaleGeneration
        );
        assert_eq!(
            sm.apply(NodeEvent::RevokeReadiness { generation: 12 }),
            NodeAction::None
        );
        // Reaching motion deadline MUST enter WaitingForNativeFrame, NOT reveal prematurely!
        assert_eq!(
            sm.apply(NodeEvent::MotionDeadlineReached {
                generation: 12,
                now_ns: 220_000_000,
                wait_if_unready: Some((450_000_000, WaitReason::ExposedRegionPaint)),
                handoff_fade_ns: 0,
            }),
            NodeAction::EnterWait {
                generation: 12,
                reason: WaitReason::ExposedRegionPaint,
                hard_deadline_ns: 450_000_000,
            }
        );
        // Extending wait deadline for a 32ms visual blend prevents false BoundedTimeout at 450ms.
        assert_eq!(
            sm.apply(NodeEvent::ExtendWaitDeadline {
                generation: 12,
                min_deadline_ns: 488_000_000,
            }),
            NodeAction::None
        );
        assert_eq!(
            sm.apply(NodeEvent::Tick {
                now_ns: 460_000_000,
                timeout_fade_ns: 0,
            }),
            NodeAction::None
        );
        assert_eq!(
            sm.apply(NodeEvent::FrameValidated {
                generation: 12,
                now_ns: 488_000_000,
                fade_ns: 0,
                reason: HandoffReason::ValidatedFrame,
            }),
            NodeAction::RevealNativeAndIdle {
                generation: 12,
                reason: HandoffReason::ValidatedFrame,
            }
        );
    }
}
