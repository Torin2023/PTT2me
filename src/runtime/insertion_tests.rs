use super::*;
use crate::output_preferences::{
    OutputPreferenceController, OutputPreferenceError, OutputPreferenceRepository,
    RawOutputPreferenceStore,
};
use crate::runtime::preferences::apply_output_menu_command;

type Events = Rc<RefCell<Vec<(u64, &'static str)>>>;

struct Clipboard {
    id: u64,
    events: Events,
}

impl PasteInsertion for Clipboard {
    fn paste(&mut self) -> Result<(), InsertError> {
        self.events.borrow_mut().push((self.id, "paste"));
        Ok(())
    }

    fn can_confirm_paste(&self) -> bool {
        true
    }

    fn restore(&mut self) -> Result<(), InsertError> {
        self.events.borrow_mut().push((self.id, "restore"));
        Ok(())
    }

    fn restore_after_paste_failure(&mut self, _: InsertError) -> InsertError {
        panic!("synthetic paste cannot fail")
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        self.events.borrow_mut().push((self.id, "drop"));
    }
}

struct Fixture {
    lane: InsertionRuntime<Clipboard>,
    events: Events,
    now: Instant,
    scheduled: Option<(Instant, TimerKind)>,
}

impl PasteFlowBoundary for Fixture {
    fn schedule(&mut self, kind: TimerKind, delay_ms: u64) {
        assert!(self.scheduled.is_none(), "replaced a live timer");
        self.scheduled = Some((self.now + Duration::from_millis(delay_ms), kind));
    }

    fn now(&self) -> Instant {
        self.now
    }
}

impl Fixture {
    fn new() -> Self {
        Self {
            lane: InsertionRuntime::new(),
            events: Rc::default(),
            now: Instant::now(),
            scheduled: None,
        }
    }

    fn queue(&mut self, generation: u64) {
        assert!(self.lane.queue.park(QueuedInsertion {
            generation,
            text: generation.to_string(),
            append_space: false,
        }));
    }

    fn begin(&mut self, delay: ClipboardRestoreDelay) {
        let ProbeAdmission::Ready(queued, ()) = self.lane.admit(self.now, || Some(())) else {
            panic!("expected a waiting phrase");
        };
        let id = queued.text.parse().unwrap();
        assert_eq!(queued.generation, id);
        self.events.borrow_mut().push((id, "snapshot"));
        let clipboard = Clipboard {
            id,
            events: self.events.clone(),
        };
        self.lane.pending = Some(PasteFlow::begin(id, clipboard, delay, self));
    }

    fn fire(&mut self, kind: TimerKind) -> Option<PasteOutcome> {
        let (due, scheduled) = self.scheduled.take().unwrap();
        assert_eq!(scheduled, kind);
        self.now = due;
        let flow = self.lane.take_due(kind).unwrap();
        let (pending, outcome) = flow.advance(kind, self);
        self.lane.pending = pending;
        outcome
    }
}

#[test]
fn overlapping_phrases_use_one_clipboard_and_deliver_in_order_without_loss_or_replay() {
    const COUNT: u64 = 2_048;
    let mut fixture = Fixture::new();
    fixture.queue(1);
    for id in 1..=COUNT {
        fixture.begin(ClipboardRestoreDelay::default());
        assert!(fixture
            .lane
            .take_due(TimerKind::PasteCommand(id - 1))
            .is_none());
        assert_eq!(
            fixture.fire(TimerKind::PasteCommand(id)),
            Some(PasteOutcome::Delivered)
        );
        assert!(fixture.lane.take_due(TimerKind::PasteCommand(id)).is_none());
        assert!(fixture
            .lane
            .take_due(TimerKind::RestorePasteboard(id - 1))
            .is_none());
        if id < COUNT {
            fixture.queue(id + 1);
        }
        assert!(matches!(
            fixture.lane.admit(fixture.now, || -> Option<()> {
                panic!("a probe ran before the previous owner released the clipboard")
            }),
            ProbeAdmission::Idle
        ));
        assert_eq!(fixture.fire(TimerKind::ConfirmPaste(id)), None);
        assert_eq!(
            fixture.fire(TimerKind::RestorePasteboard(id)),
            Some(PasteOutcome::Restored(Ok(())))
        );
    }
    assert!(fixture.lane.pending.is_none());
    assert!(fixture.scheduled.is_none());
    assert!(matches!(
        fixture.lane.admit(fixture.now, || Some(())),
        ProbeAdmission::Idle
    ));
    let events = fixture.events.borrow();
    assert_eq!(events.len(), COUNT as usize * 4);
    for (id, actual) in (1..=COUNT).zip(events.as_chunks::<4>().0) {
        assert_eq!(
            *actual,
            ["snapshot", "paste", "restore", "drop"].map(|step| (id, step))
        );
    }
}

#[test]
fn queued_probe_retry_keeps_the_original_deadline_until_admission() {
    let mut fixture = Fixture::new();
    fixture.queue(1);
    let deadline = fixture.now + Duration::from_millis(10);
    fixture.lane.preparation_deadline = Some(deadline);
    assert!(matches!(
        fixture
            .lane
            .admit(deadline - Duration::from_millis(1), || None::<()>),
        ProbeAdmission::Retry
    ));
    assert_eq!(fixture.lane.preparation_deadline, Some(deadline));
    fixture.now = deadline;
    fixture.begin(ClipboardRestoreDelay::default());
    assert!(fixture.lane.preparation_deadline.is_none());
    assert_eq!(fixture.lane.restore_pending(), Ok(()));
    assert_eq!(fixture.lane.restore_pending(), Ok(()));
    assert_eq!(
        *fixture.events.borrow(),
        [(1, "snapshot"), (1, "restore"), (1, "drop")]
    );
}

#[derive(Default)]
struct DelayStore(Option<isize>);

impl RawOutputPreferenceStore for DelayStore {
    fn postprocess(&self) -> Option<bool> {
        None
    }
    fn set_postprocess(&mut self, _: bool) -> Result<(), OutputPreferenceError> {
        panic!("changing the delay cannot change postprocessing")
    }

    fn append_space(&self) -> Option<bool> {
        None
    }

    fn set_append_space(&mut self, _: bool) -> Result<(), OutputPreferenceError> {
        panic!("changing the delay must not change append-space")
    }

    fn restore_delay_ms(&self) -> Option<isize> {
        self.0
    }

    fn set_restore_delay_ms(&mut self, value: isize) -> Result<(), OutputPreferenceError> {
        self.0 = Some(value);
        Ok(())
    }
}

#[test]
fn menu_delay_change_during_confirmation_only_affects_the_next_transaction() {
    let mut preferences =
        OutputPreferenceController::load(OutputPreferenceRepository::new(DelayStore::default()));
    let mut fixture = Fixture::new();
    fixture.queue(1);
    fixture.begin(preferences.current().restore_delay);
    assert_eq!(
        fixture.fire(TimerKind::PasteCommand(1)),
        Some(PasteOutcome::Delivered)
    );
    let first_delivery = fixture.now;
    fixture.queue(2);
    apply_output_menu_command(
        MenuCommand::SetClipboardRestoreDelay(ClipboardRestoreDelay::Ms250),
        &mut preferences,
    )
    .unwrap();
    assert_eq!(fixture.fire(TimerKind::ConfirmPaste(1)), None);
    assert_eq!(
        fixture.fire(TimerKind::RestorePasteboard(1)),
        Some(PasteOutcome::Restored(Ok(())))
    );
    assert_eq!(fixture.now - first_delivery, Duration::from_millis(750));

    fixture.begin(preferences.current().restore_delay);
    assert_eq!(
        fixture.fire(TimerKind::PasteCommand(2)),
        Some(PasteOutcome::Delivered)
    );
    let second_delivery = fixture.now;
    assert_eq!(fixture.fire(TimerKind::ConfirmPaste(2)), None);
    assert_eq!(
        fixture.fire(TimerKind::RestorePasteboard(2)),
        Some(PasteOutcome::Restored(Ok(())))
    );
    assert_eq!(fixture.now - second_delivery, Duration::from_millis(250));
}

#[test]
fn queued_output_snapshots_opt_in_formatting_without_changing_append_space() {
    use crate::output_preferences::OutputPreferences;
    let text = "Дата: 29 февраля 2024 года.";
    let mut prefs = OutputPreferences::default();
    let first = QueuedInsertion::from_recognition(1, text.into(), prefs);
    assert_eq!(first.text, text);
    assert!(!first.append_space);
    prefs.postprocess = true;
    prefs.append_space = true;
    let second = QueuedInsertion::from_recognition(2, text.into(), prefs);
    assert_eq!(second.text, "Дата: 29.02.2024.");
    assert!(second.append_space);
    prefs.postprocess = false;
    let third = QueuedInsertion::from_recognition(3, text.into(), prefs);
    assert_eq!(third.text, text);
    assert!(third.append_space);
    assert_eq!(second.text, "Дата: 29.02.2024.");

    // Exercise the same output path used for recognition and insertion, with
    // the actual examples reported on 3.1.1, not only artificial speech cues.
    for (input, expected) in [
        ("04 42 13/5.", "044213/5."),
        ("Номер 04 42 1 3 05.", "Номер 04421305."),
        ("0, 3, 1, 6, 7, 1.", "031671."),
        ("Дело номер: 03 1 6 7 1.", "Дело номер: 031671."),
        (
            "Номер ноль четыре сорок два тринадцать дробь пять.",
            "Номер 044213/5.",
        ),
        ("Номера сорок два, тринадцать и пять.", "Номера 42, 13 и 5."),
        (
            "Двадцать третье декабря две тысячи двадцать шестого года.",
            "23.12.2026.",
        ),
    ] {
        prefs.postprocess = false;
        let disabled = QueuedInsertion::from_recognition(4, input.into(), prefs);
        assert_eq!(disabled.text, input);
        prefs.postprocess = true;
        let enabled = QueuedInsertion::from_recognition(5, input.into(), prefs);
        assert_eq!(enabled.text, expected);
        assert!(enabled.append_space);
        assert_eq!(disabled.text, input);
    }
}
