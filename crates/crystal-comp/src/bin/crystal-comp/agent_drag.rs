//! Plays the AI connection's `drag` through the input router, as a person's
//! hand would: press at the start, move in steps (so the client starts its
//! own drag and drop and targets hear enter and motion), check the drop point
//! again, and release there or, when something else covers it, back at the
//! start. The deadlines exist only while a drag runs.

use crystal_comp::a11y::wire::{OUTCOME_BUSY, OUTCOME_OK, OUTCOME_REFUSED};
use crystal_comp::desktop::InputEvent;
use crystal_comp::inner::agent_input::AgentDrag;
use std::time::{Duration, Instant};

/// After the press, before the first move: the client starts its drag.
const PRESS_HOLD: Duration = Duration::from_millis(80);
/// Between moves.
const STEP: Duration = Duration::from_millis(16);
const STEPS: u32 = 16;
/// Over the drop point before the release, so the target takes the offer.
const DROP_HOLD: Duration = Duration::from_millis(120);
const BTN_LEFT: u32 = 0x110;

/// A drag in progress.
pub(super) struct DragRun {
    drag: AgentDrag,
    /// Where the pointer ends, in output logical pixels (the drop point
    /// as it was when the drag began; checked again before the release).
    to: (f64, f64),
    /// Moves made; `STEPS + 1` once over the drop point.
    step: u32,
    next_at: Instant,
}

/// What the loop does on a turn of a [`DragRun`].
pub(super) enum Step {
    /// Feed these events (output logical pixels), then wait for
    /// [`DragRun::deadline`].
    Input(Vec<InputEvent>),
    /// Feed these, then the drag is over: answer `outcome`.
    Done(Vec<InputEvent>, u32),
}

impl DragRun {
    /// Starts `drag`, whose drop point is `to` now: the pointer goes to the
    /// start and the button goes down.
    pub(super) fn start(drag: AgentDrag, to: (f64, f64), now: Instant) -> (Self, Vec<InputEvent>) {
        let (x, y) = drag.from;
        let events = vec![
            InputEvent::PointerMotion { x, y },
            InputEvent::PointerButton {
                button: BTN_LEFT,
                pressed: true,
            },
        ];
        (
            Self {
                drag,
                to,
                step: 0,
                next_at: now + PRESS_HOLD,
            },
            events,
        )
    }

    pub(super) fn deadline(&self) -> Instant {
        self.next_at
    }

    pub(super) fn drag(&self) -> &AgentDrag {
        &self.drag
    }

    /// The next step when its time came; `drop_point` is where the drop
    /// window takes the pointer now (`None`: covered or gone), `locked` ends
    /// the drag where it is.
    pub(super) fn advance(
        &mut self,
        now: Instant,
        drop_point: impl FnOnce() -> Option<(f64, f64)>,
        locked: bool,
    ) -> Option<Step> {
        let release = InputEvent::PointerButton {
            button: BTN_LEFT,
            pressed: false,
        };
        if locked {
            return Some(Step::Done(vec![release], OUTCOME_BUSY));
        }
        if now < self.next_at {
            return None;
        }
        if self.step < STEPS {
            self.step += 1;
            let t = f64::from(self.step) / f64::from(STEPS);
            let (x0, y0) = self.drag.from;
            let (x1, y1) = self.to;
            self.next_at = now + if self.step == STEPS { DROP_HOLD } else { STEP };
            return Some(Step::Input(vec![InputEvent::PointerMotion {
                x: x0 + (x1 - x0) * t,
                y: y0 + (y1 - y0) * t,
            }]));
        }
        // Over the drop point: release only where the drop window is.
        match drop_point() {
            Some((x, y)) => Some(Step::Done(
                vec![InputEvent::PointerMotion { x, y }, release],
                OUTCOME_OK,
            )),
            None => {
                let (x, y) = self.drag.from;
                Some(Step::Done(
                    vec![InputEvent::PointerMotion { x, y }, release],
                    OUTCOME_REFUSED,
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drag() -> AgentDrag {
        AgentDrag {
            consumer: 1,
            serial: 2,
            from: (10.0, 10.0),
            to: (3, 4),
            to_point: (5, 5),
        }
    }

    #[test]
    fn a_drag_presses_moves_in_steps_and_releases_on_the_drop_point() {
        let now = Instant::now();
        let (mut run, events) = DragRun::start(drag(), (110.0, 10.0), now);
        assert!(matches!(
            events[1],
            InputEvent::PointerButton { pressed: true, .. }
        ));
        assert!(run.advance(now, || None, false).is_none(), "holds first");
        let mut at = run.deadline();
        let mut moves = 0;
        loop {
            match run.advance(at, || Some((110.5, 10.5)), false).unwrap() {
                Step::Input(events) => {
                    moves += events.len();
                    at = run.deadline();
                }
                Step::Done(events, outcome) => {
                    assert_eq!(outcome, OUTCOME_OK);
                    assert_eq!(
                        events,
                        [
                            InputEvent::PointerMotion { x: 110.5, y: 10.5 },
                            InputEvent::PointerButton {
                                button: BTN_LEFT,
                                pressed: false
                            }
                        ]
                    );
                    break;
                }
            }
        }
        assert_eq!(moves, STEPS as usize);
    }

    #[test]
    fn a_covered_drop_point_cancels_back_at_the_start() {
        let now = Instant::now();
        let (mut run, _) = DragRun::start(drag(), (110.0, 10.0), now);
        for _ in 0..=STEPS {
            run.advance(run.deadline(), || None, false);
        }
        let Some(Step::Done(events, outcome)) = run.advance(run.deadline(), || None, false) else {
            panic!("not done");
        };
        assert_eq!(outcome, OUTCOME_REFUSED);
        assert_eq!(events[0], InputEvent::PointerMotion { x: 10.0, y: 10.0 });
        let (mut run, _) = DragRun::start(drag(), (110.0, 10.0), now);
        assert!(matches!(
            run.advance(now, || None, true),
            Some(Step::Done(_, OUTCOME_BUSY))
        ));
    }
}
