//! UI-76: when a Sin90 reminder comes due, the daemon itself raises a system
//! notification, rings, and (if AgentEar is attached) speaks it — so the
//! reminder still reaches the user with the desktop window closed.
//!
//! Sin90 reports the fire through the ordinary module event channel
//! (`_a24/events/emit`), which lands on the [`EventsHub`] as
//! `type = "module"`, `module = "sin90"`, `kind = "reminder.due"`. This task
//! is one more subscriber of that hub; it adds no route and no protocol type.
//!
//! The three actions run concurrently and independently: a failure in one is
//! logged and never stops the other two. `A24_REMINDER_ALERT=off` keeps the
//! task from starting at all.

use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::sync::Arc;

use agent24_attach::attach_registry::{AttachRegistry, CommandRefusal};
use agent24_protocol::EventBody;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;

use crate::attach_commands::{HostCommandError, send_host_command};
use crate::events::EventsHub;

/// `A24_REMINDER_ALERT=off` disables the whole task (tests, CI).
pub(crate) const ENV_SWITCH: &str = "A24_REMINDER_ALERT";

const SIN90_MODULE: &str = "sin90";
const REMINDER_DUE_KIND: &str = "reminder.due";
/// How many recent `fire_id`s are remembered for de-duplication.
const DEDUP_CAPACITY: usize = 256;

const NOTIFICATION_TITLE: &str = "Agent24 提醒";
const AGENTEAR_MODULE: &str = "agentear";
const SPEAK_COMMAND: &str = "speak";
const AGENTEAR_COMMAND_SCHEMA: &str = "agentear.command/1";

/// The inner `payload` of a `sin90` / `reminder.due` module event. The shape
/// is a fixed contract with Sin90; unknown extra fields are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct ReminderDue {
    pub reminder_id: String,
    pub title: String,
    pub note: Option<String>,
    pub repeat: String,
    pub scheduled_for: String,
    pub fired_at: String,
    pub fire_id: String,
}

/// Why an event was not turned into a [`ReminderDue`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NotAReminder {
    /// Some other event — not ours, nothing to log.
    Unrelated,
    /// A `reminder.due` whose payload does not match the contract.
    Malformed(String),
}

pub(crate) fn parse_reminder_due(body: &EventBody) -> Result<ReminderDue, NotAReminder> {
    let EventBody::Module(event) = body else {
        return Err(NotAReminder::Unrelated);
    };
    if event.module != SIN90_MODULE || event.kind != REMINDER_DUE_KIND {
        return Err(NotAReminder::Unrelated);
    }
    ReminderDue::deserialize(&event.payload).map_err(|e| NotAReminder::Malformed(e.to_string()))
}

/// Bounded memory of recent `fire_id`s; the oldest is forgotten first.
#[derive(Debug)]
pub(crate) struct RecentFires {
    capacity: usize,
    order: VecDeque<String>,
    seen: HashSet<String>,
}

impl RecentFires {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            order: VecDeque::with_capacity(capacity),
            seen: HashSet::with_capacity(capacity),
        }
    }

    /// `true` the first time a `fire_id` is seen, `false` for a repeat.
    pub(crate) fn first_time(&mut self, fire_id: &str) -> bool {
        if self.seen.contains(fire_id) {
            return false;
        }
        if self.order.len() >= self.capacity
            && let Some(oldest) = self.order.pop_front()
        {
            self.seen.remove(&oldest);
        }
        self.order.push_back(fire_id.to_owned());
        self.seen.insert(fire_id.to_owned());
        true
    }
}

/// What the system notification shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Notification {
    pub title: String,
    pub subtitle: String,
    pub body: String,
}

/// What AgentEar is asked to say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Speech {
    pub text: String,
    pub lang: &'static str,
}

/// The three things done when a reminder fires. Injected so tests never show
/// a real notification or make a sound.
pub(crate) trait AlertActions: Send + Sync + 'static {
    fn notify(&self, notification: Notification)
    -> impl Future<Output = Result<(), String>> + Send;
    fn ring(&self) -> impl Future<Output = Result<(), String>> + Send;
    fn speak(&self, speech: Speech) -> impl Future<Output = Result<(), String>> + Send;
}

fn notification_for(due: &ReminderDue) -> Notification {
    let note = due.note.as_deref().map(str::trim).filter(|n| !n.is_empty());
    let body = match note {
        Some(note) => note.to_owned(),
        None => local_clock(&due.scheduled_for, &chrono::Local)
            .or_else(|| local_clock(&due.fired_at, &chrono::Local))
            .unwrap_or_else(|| due.scheduled_for.clone()),
    };
    Notification {
        title: NOTIFICATION_TITLE.to_owned(),
        subtitle: due.title.clone(),
        body,
    }
}

/// `HH:MM` of an RFC 3339 instant in `zone`; `None` if it does not parse.
fn local_clock<Tz>(rfc3339: &str, zone: &Tz) -> Option<String>
where
    Tz: chrono::TimeZone,
    Tz::Offset: std::fmt::Display,
{
    let instant = chrono::DateTime::parse_from_rfc3339(rfc3339).ok()?;
    Some(instant.with_timezone(zone).format("%H:%M").to_string())
}

/// The `lang` values are the ones the desktop's `sendSpeak` already sends
/// (`zh-CN` / `en-US`).
fn speech_for(due: &ReminderDue) -> Speech {
    if due.title.chars().any(is_cjk) {
        Speech {
            text: format!("提醒：{}", due.title),
            lang: "zh-CN",
        }
    } else {
        Speech {
            text: format!("Reminder: {}", due.title),
            lang: "en-US",
        }
    }
}

fn is_cjk(c: char) -> bool {
    matches!(
        c,
        '\u{3040}'..='\u{30FF}'   // Hiragana, Katakana
        | '\u{3400}'..='\u{4DBF}' // CJK Extension A
        | '\u{4E00}'..='\u{9FFF}' // CJK Unified Ideographs
        | '\u{AC00}'..='\u{D7AF}' // Hangul syllables
    )
}

/// Run the three actions for one fire. They run concurrently; each failure is
/// logged and none affects the others.
pub(crate) async fn alert<A: AlertActions>(actions: &A, due: &ReminderDue) {
    tracing::info!(
        reminder_id = %due.reminder_id,
        fire_id = %due.fire_id,
        repeat = %due.repeat,
        "reminder due — alerting"
    );
    let (notified, rang, spoke) = tokio::join!(
        actions.notify(notification_for(due)),
        actions.ring(),
        actions.speak(speech_for(due)),
    );
    for (action, outcome) in [("notify", notified), ("ring", rang), ("speak", spoke)] {
        if let Err(e) = outcome {
            tracing::warn!(fire_id = %due.fire_id, action, "reminder alert action failed: {e}");
        }
    }
}

/// Decide what to do with one hub event: `Some` exactly when it is a
/// well-formed reminder fire not seen before.
fn accept(recent: &mut RecentFires, body: &EventBody) -> Option<ReminderDue> {
    match parse_reminder_due(body) {
        Ok(due) => {
            if recent.first_time(&due.fire_id) {
                Some(due)
            } else {
                tracing::debug!(fire_id = %due.fire_id, "duplicate reminder fire ignored");
                None
            }
        }
        Err(NotAReminder::Unrelated) => None,
        Err(NotAReminder::Malformed(why)) => {
            tracing::warn!("dropping a sin90 reminder.due event with a bad payload: {why}");
            None
        }
    }
}

async fn run<A: AlertActions>(
    mut events: tokio::sync::broadcast::Receiver<(String, EventBody)>,
    actions: Arc<A>,
    cancel: CancellationToken,
) {
    let mut recent = RecentFires::new(DEDUP_CAPACITY);
    loop {
        let received = tokio::select! {
            () = cancel.cancelled() => return,
            received = events.recv() => received,
        };
        match received {
            Ok((_ts, body)) => {
                if let Some(due) = accept(&mut recent, &body) {
                    // Its own task, so a slow action (three chimes, a 5s
                    // speak deadline) never delays the next fire.
                    let actions = Arc::clone(&actions);
                    tokio::spawn(async move { alert(actions.as_ref(), &due).await });
                }
            }
            Err(RecvError::Lagged(missed)) => {
                tracing::warn!(
                    "reminder alert fell behind the event bus; {missed} events were skipped"
                );
            }
            Err(RecvError::Closed) => return,
        }
    }
}

fn disabled_by(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim().eq_ignore_ascii_case("off"))
}

/// Start the background task, unless `A24_REMINDER_ALERT=off`. It ends with
/// `cancel`, the same token the scheduler's loops stop on.
pub(crate) fn start(
    events: &EventsHub,
    attach_registry: Arc<AttachRegistry>,
    cancel: CancellationToken,
) {
    if disabled_by(std::env::var(ENV_SWITCH).ok().as_deref()) {
        tracing::info!("reminder alerts are off ({ENV_SWITCH}=off)");
        return;
    }
    let actions = Arc::new(SystemActions { attach_registry });
    tokio::spawn(run(events.subscribe(), actions, cancel));
}

/// The real thing: `osascript`, `afplay`, and AgentEar's `speak`.
struct SystemActions {
    attach_registry: Arc<AttachRegistry>,
}

impl AlertActions for SystemActions {
    async fn notify(&self, notification: Notification) -> Result<(), String> {
        system::notify(&notification).await
    }

    async fn ring(&self) -> Result<(), String> {
        system::ring().await
    }

    async fn speak(&self, speech: Speech) -> Result<(), String> {
        let body = speak_command_body(&speech, &format!("cmd_{}", uuid::Uuid::new_v4().simple()));
        match send_host_command(&self.attach_registry, AGENTEAR_MODULE, SPEAK_COMMAND, body).await {
            Ok(_accepted) => Ok(()),
            // AgentEar is not registered, or not attached right now: there is
            // simply nobody to speak. Not a failure.
            Err(HostCommandError::Refused(
                CommandRefusal::NotDeclared | CommandRefusal::NotReady,
            )) => {
                tracing::debug!("AgentEar is not attached; reminder not spoken");
                Ok(())
            }
            Err(HostCommandError::Refused(CommandRefusal::Busy)) => {
                Err("AgentEar already has the maximum number of commands in flight".to_owned())
            }
            Err(HostCommandError::Call(e)) => Err(format!("AgentEar speak failed: {e:?}")),
        }
    }
}

/// The `agentear.command/1` envelope, same shape as the desktop's `sendSpeak`.
fn speak_command_body(speech: &Speech, command_id: &str) -> Map<String, Value> {
    let mut body = Map::new();
    body.insert("schema".to_owned(), json!(AGENTEAR_COMMAND_SCHEMA));
    body.insert("command_id".to_owned(), json!(command_id));
    body.insert("type".to_owned(), json!(SPEAK_COMMAND));
    body.insert(
        "payload".to_owned(),
        json!({ "text": speech.text, "lang": speech.lang }),
    );
    body
}

/// The AppleScript source lines. They contain NO user text: the notification's
/// words reach the script only as `argv` items, so nothing a reminder says can
/// be interpreted as script.
#[cfg(any(target_os = "macos", test))]
const NOTIFY_SCRIPT: [&str; 3] = [
    "on run argv",
    "display notification (item 1 of argv) with title (item 2 of argv) subtitle (item 3 of argv)",
    "end run",
];

/// `osascript`'s arguments: the fixed script, `--`, then body, title, subtitle.
#[cfg(any(target_os = "macos", test))]
fn osascript_args(notification: &Notification) -> Vec<String> {
    let mut args = Vec::with_capacity(NOTIFY_SCRIPT.len() * 2 + 4);
    for line in NOTIFY_SCRIPT {
        args.push("-e".to_owned());
        args.push(line.to_owned());
    }
    args.push("--".to_owned());
    args.push(notification.body.clone());
    args.push(notification.title.clone());
    args.push(notification.subtitle.clone());
    args
}

#[cfg(target_os = "macos")]
mod system {
    use std::process::Stdio;
    use std::time::Duration;

    use tokio::process::Command;

    use super::{Notification, osascript_args};

    const OSASCRIPT: &str = "/usr/bin/osascript";
    const AFPLAY: &str = "/usr/bin/afplay";
    const CHIME: &str = "/System/Library/Sounds/Glass.aiff";
    const CHIME_REPEATS: usize = 3;
    const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

    /// Run to completion with no stdin, bounded by [`COMMAND_TIMEOUT`]. A
    /// command that overruns is killed when its future is dropped.
    async fn run_quietly(mut command: Command, what: &str) -> Result<(), String> {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let output = tokio::time::timeout(COMMAND_TIMEOUT, command.output())
            .await
            .map_err(|_| format!("{what} did not finish within {COMMAND_TIMEOUT:?}"))?
            .map_err(|e| format!("{what} could not be started: {e}"))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(format!(
                "{what} exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
    }

    pub(super) async fn notify(notification: &Notification) -> Result<(), String> {
        let mut command = Command::new(OSASCRIPT);
        command.args(osascript_args(notification));
        run_quietly(command, "osascript").await
    }

    pub(super) async fn ring() -> Result<(), String> {
        match tokio::fs::try_exists(CHIME).await {
            Ok(true) => {}
            Ok(false) => {
                tracing::info!("{CHIME} is missing; reminder chime skipped");
                return Ok(());
            }
            Err(e) => return Err(format!("could not check {CHIME}: {e}")),
        }
        for _ in 0..CHIME_REPEATS {
            let mut command = Command::new(AFPLAY);
            command.arg(CHIME);
            run_quietly(command, "afplay").await?;
        }
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
mod system {
    use super::Notification;

    pub(super) async fn notify(_notification: &Notification) -> Result<(), String> {
        tracing::info!("system notifications are only implemented on macOS; skipped");
        Ok(())
    }

    pub(super) async fn ring() -> Result<(), String> {
        tracing::info!("the reminder chime is only implemented on macOS; skipped");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::Mutex;

    use agent24_protocol::events::ModuleEventPayload;

    use super::*;

    fn payload(fire_id: &str) -> Value {
        json!({
            "reminder_id": "rem_1",
            "title": "喝水",
            "note": "站起来走两步",
            "repeat": "daily",
            "scheduled_for": "2026-12-14T09:00:00+08:00",
            "fired_at": "2026-12-14T09:00:02+08:00",
            "fire_id": fire_id,
        })
    }

    fn module_event(module: &str, kind: &str, payload: Value) -> EventBody {
        let Value::Object(payload) = payload else {
            panic!("payload must be an object");
        };
        EventBody::Module(ModuleEventPayload {
            module: module.to_owned(),
            kind: kind.to_owned(),
            payload,
        })
    }

    fn due(title: &str, note: Option<&str>) -> ReminderDue {
        ReminderDue {
            reminder_id: "rem_1".to_owned(),
            title: title.to_owned(),
            note: note.map(str::to_owned),
            repeat: "none".to_owned(),
            scheduled_for: "2026-12-14T09:00:00+08:00".to_owned(),
            fired_at: "2026-12-14T09:00:02+08:00".to_owned(),
            fire_id: "fire_1".to_owned(),
        }
    }

    #[derive(Default)]
    struct FakeActions {
        notified: Mutex<Vec<Notification>>,
        rings: Mutex<usize>,
        spoken: Mutex<Vec<Speech>>,
        fail_notify: bool,
        fail_ring: bool,
        fail_speak: bool,
    }

    impl AlertActions for FakeActions {
        async fn notify(&self, notification: Notification) -> Result<(), String> {
            self.notified.lock().unwrap().push(notification);
            if self.fail_notify {
                Err("notify broke".to_owned())
            } else {
                Ok(())
            }
        }

        async fn ring(&self) -> Result<(), String> {
            *self.rings.lock().unwrap() += 1;
            if self.fail_ring {
                Err("ring broke".to_owned())
            } else {
                Ok(())
            }
        }

        async fn speak(&self, speech: Speech) -> Result<(), String> {
            self.spoken.lock().unwrap().push(speech);
            if self.fail_speak {
                Err("speak broke".to_owned())
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn a_well_formed_reminder_due_event_parses() {
        let parsed =
            parse_reminder_due(&module_event("sin90", "reminder.due", payload("fire_1"))).unwrap();
        assert_eq!(parsed.reminder_id, "rem_1");
        assert_eq!(parsed.title, "喝水");
        assert_eq!(parsed.note.as_deref(), Some("站起来走两步"));
        assert_eq!(parsed.repeat, "daily");
        assert_eq!(parsed.fire_id, "fire_1");
    }

    #[test]
    fn a_null_note_parses_as_none() {
        let mut p = payload("fire_1");
        p["note"] = Value::Null;
        let parsed = parse_reminder_due(&module_event("sin90", "reminder.due", p)).unwrap();
        assert_eq!(parsed.note, None);
    }

    #[test]
    fn a_missing_or_mistyped_field_is_malformed() {
        let mut missing = payload("fire_1");
        missing.as_object_mut().unwrap().remove("fire_id");
        assert!(matches!(
            parse_reminder_due(&module_event("sin90", "reminder.due", missing)),
            Err(NotAReminder::Malformed(_))
        ));

        let mut mistyped = payload("fire_1");
        mistyped["title"] = json!(42);
        assert!(matches!(
            parse_reminder_due(&module_event("sin90", "reminder.due", mistyped)),
            Err(NotAReminder::Malformed(_))
        ));
    }

    #[test]
    fn another_module_or_kind_is_unrelated() {
        assert_eq!(
            parse_reminder_due(&module_event("agentear", "reminder.due", payload("f"))),
            Err(NotAReminder::Unrelated)
        );
        assert_eq!(
            parse_reminder_due(&module_event("sin90", "task.transitioned", payload("f"))),
            Err(NotAReminder::Unrelated)
        );
    }

    #[test]
    fn the_same_fire_id_is_accepted_only_once() {
        let mut recent = RecentFires::new(DEDUP_CAPACITY);
        let event = module_event("sin90", "reminder.due", payload("fire_1"));
        assert!(accept(&mut recent, &event).is_some());
        assert!(accept(&mut recent, &event).is_none());
        let other = module_event("sin90", "reminder.due", payload("fire_2"));
        assert!(accept(&mut recent, &other).is_some());
    }

    #[test]
    fn a_malformed_or_unrelated_event_is_not_accepted() {
        let mut recent = RecentFires::new(DEDUP_CAPACITY);
        assert!(
            accept(
                &mut recent,
                &module_event("sin90", "reminder.due", json!({}))
            )
            .is_none()
        );
        assert!(
            accept(
                &mut recent,
                &module_event("sin90", "task.transitioned", payload("fire_1"))
            )
            .is_none()
        );
    }

    #[test]
    fn the_fire_id_memory_is_bounded_and_forgets_the_oldest() {
        let mut recent = RecentFires::new(2);
        assert!(recent.first_time("a"));
        assert!(recent.first_time("b"));
        assert!(recent.first_time("c"));
        assert_eq!(recent.order.len(), 2);
        assert_eq!(recent.seen.len(), 2);
        assert!(!recent.first_time("c"));
        assert!(recent.first_time("a"), "the oldest id was forgotten");
    }

    #[tokio::test]
    async fn the_three_actions_get_the_expected_text() {
        let actions = FakeActions::default();
        alert(&actions, &due("喝水", Some("站起来走两步"))).await;
        assert_eq!(
            *actions.notified.lock().unwrap(),
            vec![Notification {
                title: "Agent24 提醒".to_owned(),
                subtitle: "喝水".to_owned(),
                body: "站起来走两步".to_owned(),
            }]
        );
        assert_eq!(*actions.rings.lock().unwrap(), 1);
        assert_eq!(
            *actions.spoken.lock().unwrap(),
            vec![Speech {
                text: "提醒：喝水".to_owned(),
                lang: "zh-CN",
            }]
        );
    }

    #[test]
    fn a_title_without_cjk_is_spoken_in_english() {
        assert_eq!(
            speech_for(&due("Stand up", None)),
            Speech {
                text: "Reminder: Stand up".to_owned(),
                lang: "en-US",
            }
        );
    }

    #[test]
    fn without_a_note_the_body_is_the_local_time_of_the_reminder() {
        let expected = chrono::DateTime::parse_from_rfc3339("2026-12-14T09:00:00+08:00")
            .unwrap()
            .with_timezone(&chrono::Local)
            .format("%H:%M")
            .to_string();
        for note in [None, Some(""), Some("   ")] {
            assert_eq!(notification_for(&due("喝水", note)).body, expected);
        }
    }

    #[test]
    fn local_clock_converts_into_the_given_zone() {
        let tokyo = chrono::FixedOffset::east_opt(9 * 3600).unwrap();
        assert_eq!(
            local_clock("2026-12-14T09:00:00+08:00", &tokyo).as_deref(),
            Some("10:00")
        );
        assert_eq!(local_clock("not a time", &tokyo), None);
    }

    #[test]
    fn an_unparseable_time_falls_back_to_the_raw_text() {
        let mut d = due("喝水", None);
        d.scheduled_for = "soon".to_owned();
        d.fired_at = "now".to_owned();
        assert_eq!(notification_for(&d).body, "soon");
    }

    #[tokio::test]
    async fn one_failing_action_does_not_stop_the_other_two() {
        for failing in 0..3 {
            let actions = FakeActions {
                fail_notify: failing == 0,
                fail_ring: failing == 1,
                fail_speak: failing == 2,
                ..FakeActions::default()
            };
            alert(&actions, &due("喝水", None)).await;
            assert_eq!(actions.notified.lock().unwrap().len(), 1);
            assert_eq!(*actions.rings.lock().unwrap(), 1);
            assert_eq!(actions.spoken.lock().unwrap().len(), 1);
        }
    }

    #[test]
    fn user_text_reaches_osascript_only_as_argv_after_the_separator() {
        let hostile = r#"x" & (do shell script "id") & "\ 'y'"#;
        let notification = Notification {
            title: NOTIFICATION_TITLE.to_owned(),
            subtitle: hostile.to_owned(),
            body: format!("note {hostile}"),
        };
        let args = osascript_args(&notification);
        let separator = args.iter().position(|a| a == "--").unwrap();

        let script = &args[..separator];
        assert_eq!(script.len(), NOTIFY_SCRIPT.len() * 2);
        for pair in script.chunks(2) {
            assert_eq!(pair[0], "-e");
            assert!(NOTIFY_SCRIPT.contains(&pair[1].as_str()));
            assert!(!pair[1].contains(hostile));
            assert!(!pair[1].contains("do shell script"));
        }
        assert_eq!(
            args[separator + 1..],
            [
                notification.body.clone(),
                NOTIFICATION_TITLE.to_owned(),
                hostile.to_owned(),
            ]
        );
    }

    #[test]
    fn the_speak_body_is_an_agentear_command_envelope() {
        let body = speak_command_body(
            &Speech {
                text: "提醒：喝水".to_owned(),
                lang: "zh-CN",
            },
            "cmd_1",
        );
        assert_eq!(
            Value::Object(body),
            json!({
                "schema": "agentear.command/1",
                "command_id": "cmd_1",
                "type": "speak",
                "payload": { "text": "提醒：喝水", "lang": "zh-CN" },
            })
        );
    }

    #[test]
    fn only_off_disables_the_task() {
        assert!(disabled_by(Some("off")));
        assert!(disabled_by(Some(" OFF ")));
        assert!(!disabled_by(Some("on")));
        assert!(!disabled_by(Some("")));
        assert!(!disabled_by(None));
    }

    #[tokio::test]
    async fn the_loop_alerts_once_per_fire_and_stops_on_cancel() {
        let hub = EventsHub::default();
        let actions = Arc::new(FakeActions::default());
        let cancel = CancellationToken::new();
        let task = tokio::spawn(run(hub.subscribe(), Arc::clone(&actions), cancel.clone()));

        hub.broadcast(module_event("sin90", "reminder.due", payload("fire_1")));
        hub.broadcast(module_event("sin90", "reminder.due", payload("fire_1")));
        hub.broadcast(module_event("sin90", "task.transitioned", json!({})));
        hub.broadcast(module_event("sin90", "reminder.due", payload("fire_2")));

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while actions.spoken.lock().unwrap().len() < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("both distinct fires must be alerted");
        assert_eq!(actions.notified.lock().unwrap().len(), 2);
        assert_eq!(*actions.rings.lock().unwrap(), 2);

        cancel.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("the task must end on cancel")
            .unwrap();
    }

    #[tokio::test]
    async fn speaking_with_agentear_absent_is_a_silent_skip() {
        let state = crate::server::tests::state().await;
        let actions = SystemActions {
            attach_registry: Arc::clone(&state.attach_registry),
        };
        let outcome = actions
            .speak(Speech {
                text: "提醒：喝水".to_owned(),
                lang: "zh-CN",
            })
            .await;
        assert_eq!(outcome, Ok(()));
    }
}
