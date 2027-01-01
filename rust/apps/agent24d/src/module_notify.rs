//! When a module event should reach the user, the daemon raises a system
//! notification, rings, and (if a speech provider is attached) speaks it — so it still
//! arrives with the desktop window closed.
//!
//! Which kinds notify is the module manifest's `notifies` list. This task
//! subscribes to every module event on the [`EventsHub`] and handles one only
//! when the emitting module declared that kind. It adds no route and no
//! protocol type.
//!
//! The payload is `fire_id`, `title`, `note` (nullable), and `scheduled_for`.
//! Any other field is ignored.
//!
//! A manifest that omits `notifies` notifies for nothing. See
//! [`NotifyTable::allows`].
//!
//! The three actions run concurrently and independently: a failure in one is
//! logged and never stops the other two. `A24_REMINDER_ALERT=off` keeps the
//! task from starting at all.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::{Arc, PoisonError, RwLock};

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

/// How many recent `fire_id`s are remembered for de-duplication.
const DEDUP_CAPACITY: usize = 256;

const NOTIFICATION_TITLE: &str = "Agent24 提醒";
const SPEECH_OUT: &str = "speech-out";
const SPEAK_COMMAND: &str = "speak";
const SPEECH_OUT_COMMAND_SCHEMA: &str = "speech-out.command/1";

/// Kinds each module declared in `notifies`. A module absent from the map
/// omitted the field and notifies for nothing.
#[derive(Debug, Clone, Default)]
pub(crate) struct NotifyTable {
    declared: HashMap<String, HashSet<String>>,
}

impl NotifyTable {
    pub(crate) fn from_catalogue(catalogue: &[crate::domain::Installed]) -> Self {
        let mut table = Self::default();
        for entry in catalogue {
            let crate::domain::Build::Package(package) = &entry.build else {
                continue;
            };
            table.set_declaration(package.manifest.name(), package.manifest.notifies());
        }
        table
    }

    /// `Some` records that list, including an empty one. `None` means the
    /// manifest omitted `notifies`, which is the same as an empty list.
    fn set_declaration(&mut self, module: &str, notifies: Option<&[String]>) {
        match notifies {
            Some(kinds) => {
                self.declared
                    .insert(module.to_owned(), kinds.iter().cloned().collect());
            }
            None => {
                self.declared.remove(module);
            }
        }
    }

    fn allows(&self, module: &str, kind: &str) -> bool {
        self.declared
            .get(module)
            .is_some_and(|kinds| kinds.contains(kind))
    }

    #[cfg(test)]
    fn only(module: &str, kinds: &[&str]) -> Self {
        let mut declared = HashMap::new();
        declared.insert(
            module.to_owned(),
            kinds.iter().map(|kind| (*kind).to_owned()).collect(),
        );
        Self { declared }
    }
}

/// Fields read from a notifying module event. Extra payload fields are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct NoticePayload {
    fire_id: String,
    title: String,
    note: Option<String>,
    scheduled_for: String,
}

/// One module event the kernel will notify for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Notice {
    pub module: String,
    pub kind: String,
    pub fire_id: String,
    pub title: String,
    pub note: Option<String>,
    pub scheduled_for: String,
}

/// Why an event was not turned into a [`Notice`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NotANotice {
    /// Some other event — not ours, nothing to log.
    Unrelated,
    /// A declared kind whose payload does not match the contract.
    Malformed(String),
}

pub(crate) fn parse_notice(body: &EventBody, table: &NotifyTable) -> Result<Notice, NotANotice> {
    let EventBody::Module(event) = body else {
        return Err(NotANotice::Unrelated);
    };
    if !table.allows(&event.module, &event.kind) {
        return Err(NotANotice::Unrelated);
    }
    let payload = NoticePayload::deserialize(&event.payload)
        .map_err(|e| NotANotice::Malformed(e.to_string()))?;
    Ok(Notice {
        module: event.module.clone(),
        kind: event.kind.clone(),
        fire_id: payload.fire_id,
        title: payload.title,
        note: payload.note,
        scheduled_for: payload.scheduled_for,
    })
}

/// Bounded memory of recent `(module, fire_id)` pairs; the oldest is forgotten first.
#[derive(Debug)]
pub(crate) struct RecentFires {
    capacity: usize,
    order: VecDeque<(String, String)>,
    seen: HashSet<(String, String)>,
}

impl RecentFires {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            order: VecDeque::with_capacity(capacity),
            seen: HashSet::with_capacity(capacity),
        }
    }

    /// `true` the first time this module's `fire_id` is seen, `false` for a repeat.
    /// The same id from another module is a different fire.
    pub(crate) fn first_time(&mut self, module: &str, fire_id: &str) -> bool {
        let key = (module.to_owned(), fire_id.to_owned());
        if self.seen.contains(&key) {
            return false;
        }
        if self.order.len() >= self.capacity
            && let Some(oldest) = self.order.pop_front()
        {
            self.seen.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.seen.insert(key);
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

/// What the speech provider is asked to say.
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

fn notification_for(due: &Notice) -> Notification {
    let note = due.note.as_deref().map(str::trim).filter(|n| !n.is_empty());
    let body = match note {
        Some(note) => note.to_owned(),
        None => local_clock(&due.scheduled_for, &chrono::Local)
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
fn speech_for(due: &Notice) -> Speech {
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
pub(crate) async fn alert<A: AlertActions>(actions: &A, due: &Notice) {
    tracing::info!(
        module = %due.module,
        kind = %due.kind,
        fire_id = %due.fire_id,
        "module event — notifying"
    );
    let (notified, rang, spoke) = tokio::join!(
        actions.notify(notification_for(due)),
        actions.ring(),
        actions.speak(speech_for(due)),
    );
    for (action, outcome) in [("notify", notified), ("ring", rang), ("speak", spoke)] {
        if let Err(e) = outcome {
            tracing::warn!(fire_id = %due.fire_id, action, "module notify action failed: {e}");
        }
    }
}

/// Decide what to do with one hub event: `Some` exactly when it is a
/// well-formed declared fire not seen before.
fn accept_shared(
    recent: &mut RecentFires,
    body: &EventBody,
    table: &RwLock<NotifyTable>,
) -> Option<Notice> {
    let guard = table.read().unwrap_or_else(PoisonError::into_inner);
    accept(recent, body, &guard)
}

/// Write one activated package's `notifies` into the live table `start` shares
/// with the background task.
pub(crate) fn record_activated(
    table: &RwLock<NotifyTable>,
    module: &str,
    notifies: Option<&[String]>,
) {
    table
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .set_declaration(module, notifies);
}

fn accept(recent: &mut RecentFires, body: &EventBody, table: &NotifyTable) -> Option<Notice> {
    match parse_notice(body, table) {
        Ok(due) => {
            if recent.first_time(&due.module, &due.fire_id) {
                Some(due)
            } else {
                tracing::debug!(fire_id = %due.fire_id, "duplicate module notify fire ignored");
                None
            }
        }
        Err(NotANotice::Unrelated) => None,
        Err(NotANotice::Malformed(why)) => {
            tracing::warn!("dropping a module notify event with a bad payload: {why}");
            None
        }
    }
}

async fn run<A: AlertActions>(
    mut events: tokio::sync::broadcast::Receiver<(String, EventBody)>,
    actions: Arc<A>,
    cancel: CancellationToken,
    table: Arc<RwLock<NotifyTable>>,
) {
    let mut recent = RecentFires::new(DEDUP_CAPACITY);
    loop {
        let received = tokio::select! {
            () = cancel.cancelled() => return,
            received = events.recv() => received,
        };
        match received {
            Ok((_ts, body)) => {
                if let Some(due) = accept_shared(&mut recent, &body, &table) {
                    // Its own task, so a slow action (three chimes, a 5s
                    // speak deadline) never delays the next fire.
                    let actions = Arc::clone(&actions);
                    tokio::spawn(async move { alert(actions.as_ref(), &due).await });
                }
            }
            Err(RecvError::Lagged(missed)) => {
                tracing::warn!(
                    "module notify fell behind the event bus; {missed} events were skipped"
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
///
/// `catalogue` seeds `table`. A package activated later updates that same
/// table through [`record_activated`]; the task reads it on each event.
pub(crate) fn start(
    events: &EventsHub,
    attach_registry: Arc<AttachRegistry>,
    cancel: CancellationToken,
    table: &Arc<RwLock<NotifyTable>>,
    catalogue: &[crate::domain::Installed],
) {
    if disabled_by(std::env::var(ENV_SWITCH).ok().as_deref()) {
        tracing::info!("module notify is off ({ENV_SWITCH}=off)");
        return;
    }
    {
        let mut guard = table.write().unwrap_or_else(PoisonError::into_inner);
        *guard = NotifyTable::from_catalogue(catalogue);
    }
    let actions = Arc::new(SystemActions { attach_registry });
    tokio::spawn(run(events.subscribe(), actions, cancel, Arc::clone(table)));
}

/// The real thing: `osascript`, `afplay`, and an attached module's `speak`.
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
        // Registration is the trust boundary: a registered, authenticated module
        // declaring speech-out and speak may receive plaintext reminders.
        // The kernel's offer lists callbacks the module can call on the kernel.
        // Providers are found by capability, never by name; with none attached
        // the speech action is skipped (a debug log, not a failure).
        let Some(module) = self
            .attach_registry
            .ready_command_provider(SPEECH_OUT, SPEAK_COMMAND)
        else {
            tracing::debug!("speech skipped: no attached module provides speech-out with speak");
            return Ok(());
        };
        tracing::info!(provider = %module, "speech provider selected");
        let body = speak_command_body(&speech, &format!("cmd_{}", uuid::Uuid::new_v4().simple()));
        match send_host_command(&self.attach_registry, &module, SPEAK_COMMAND, body).await {
            Ok(_accepted) => Ok(()),
            Err(HostCommandError::Refused(
                CommandRefusal::NotDeclared | CommandRefusal::NotReady,
            )) => {
                // The provider rotated or drained between selection and send.
                tracing::debug!(%module, "speech skipped: module not attached or speak unavailable");
                Ok(())
            }
            Err(HostCommandError::Refused(CommandRefusal::Busy)) => Err(format!(
                "{module} already has the maximum number of commands in flight"
            )),
            Err(HostCommandError::Call(e)) => Err(format!("{module} speak failed: {e:?}")),
        }
    }
}

/// The `speech-out.command/1` envelope, same shape as the desktop's `sendSpeak`.
fn speak_command_body(speech: &Speech, command_id: &str) -> Map<String, Value> {
    let mut body = Map::new();
    body.insert("schema".to_owned(), json!(SPEECH_OUT_COMMAND_SCHEMA));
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

    fn due(title: &str, note: Option<&str>) -> Notice {
        Notice {
            module: "sin90".to_owned(),
            kind: "reminder.due".to_owned(),
            title: title.to_owned(),
            note: note.map(str::to_owned),
            scheduled_for: "2026-12-14T09:00:00+08:00".to_owned(),
            fire_id: "fire_1".to_owned(),
        }
    }

    /// What bundled Sin90 0.12 declares: `notifies: ["reminder.due"]`.
    fn sin90_declared() -> NotifyTable {
        NotifyTable::only("sin90", &["reminder.due"])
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
        let parsed = parse_notice(
            &module_event("sin90", "reminder.due", payload("fire_1")),
            &sin90_declared(),
        )
        .unwrap();
        assert_eq!(parsed.module, "sin90");
        assert_eq!(parsed.kind, "reminder.due");
        assert_eq!(parsed.title, "喝水");
        assert_eq!(parsed.note.as_deref(), Some("站起来走两步"));
        assert_eq!(parsed.scheduled_for, "2026-12-14T09:00:00+08:00");
        assert_eq!(parsed.fire_id, "fire_1");
    }

    #[test]
    fn a_null_note_parses_as_none() {
        let mut p = payload("fire_1");
        p["note"] = Value::Null;
        let parsed =
            parse_notice(&module_event("sin90", "reminder.due", p), &sin90_declared()).unwrap();
        assert_eq!(parsed.note, None);
    }

    #[test]
    fn a_missing_or_mistyped_field_is_malformed() {
        let mut missing = payload("fire_1");
        missing.as_object_mut().unwrap().remove("fire_id");
        assert!(matches!(
            parse_notice(
                &module_event("sin90", "reminder.due", missing),
                &sin90_declared()
            ),
            Err(NotANotice::Malformed(_))
        ));

        let mut mistyped = payload("fire_1");
        mistyped["title"] = json!(42);
        assert!(matches!(
            parse_notice(
                &module_event("sin90", "reminder.due", mistyped),
                &sin90_declared()
            ),
            Err(NotANotice::Malformed(_))
        ));
    }

    #[test]
    fn another_module_or_kind_is_unrelated() {
        assert_eq!(
            parse_notice(
                &module_event("voice-mod", "reminder.due", payload("f")),
                &sin90_declared()
            ),
            Err(NotANotice::Unrelated)
        );
        assert_eq!(
            parse_notice(
                &module_event("sin90", "task.transitioned", payload("f")),
                &sin90_declared()
            ),
            Err(NotANotice::Unrelated)
        );
    }

    #[test]
    fn a_declared_kind_from_any_module_notifies() {
        let table = NotifyTable::only("widgets", &["shift.ended"]);
        let mut body = json!({
            "fire_id": "fire_9",
            "title": "换班",
            "note": null,
            "scheduled_for": "2026-12-14T18:00:00+08:00",
            "ignored": true,
        });
        let parsed = parse_notice(
            &module_event("widgets", "shift.ended", body.clone()),
            &table,
        )
        .unwrap();
        assert_eq!(parsed.module, "widgets");
        assert_eq!(parsed.kind, "shift.ended");
        assert_eq!(parsed.fire_id, "fire_9");
        assert_eq!(parsed.title, "换班");
        assert_eq!(parsed.note, None);
        assert_eq!(parsed.scheduled_for, "2026-12-14T18:00:00+08:00");

        body["note"] = json!("带上钥匙");
        let mut recent = RecentFires::new(DEDUP_CAPACITY);
        let accepted = accept(
            &mut recent,
            &module_event("widgets", "shift.ended", body),
            &table,
        )
        .unwrap();
        assert_eq!(accepted.note.as_deref(), Some("带上钥匙"));
    }

    #[test]
    fn an_undeclared_kind_is_ignored() {
        let table = NotifyTable::only("widgets", &["shift.ended"]);
        assert_eq!(
            parse_notice(
                &module_event("widgets", "reminder.due", payload("f")),
                &table
            ),
            Err(NotANotice::Unrelated)
        );
        // Sin90 gets no special case: its list decides, like any module's.
        let sin90 = NotifyTable::only("sin90", &["shift.ended"]);
        assert_eq!(
            parse_notice(&module_event("sin90", "reminder.due", payload("f")), &sin90),
            Err(NotANotice::Unrelated)
        );
        let mut recent = RecentFires::new(DEDUP_CAPACITY);
        assert!(
            accept(
                &mut recent,
                &module_event("widgets", "other.kind", payload("other")),
                &table
            )
            .is_none()
        );
    }

    #[test]
    fn a_module_without_notifies_raises_no_notification() {
        // R-19 removed the old sin90 / reminder.due fallback for manifests
        // that omit `notifies`.
        let table = NotifyTable::default();
        assert_eq!(
            parse_notice(&module_event("sin90", "reminder.due", payload("f")), &table),
            Err(NotANotice::Unrelated)
        );
        let mut recent = RecentFires::new(DEDUP_CAPACITY);
        assert!(
            accept(
                &mut recent,
                &module_event("sin90", "reminder.due", payload("fire_undeclared")),
                &table
            )
            .is_none()
        );
        let mut omitted = sin90_declared();
        omitted.set_declaration("sin90", None);
        assert_eq!(
            parse_notice(
                &module_event("sin90", "reminder.due", payload("f")),
                &omitted
            ),
            Err(NotANotice::Unrelated)
        );
    }

    #[test]
    fn a_hot_activated_declaration_updates_the_shared_table() {
        let table = Arc::new(RwLock::new(NotifyTable::default()));
        let mut recent = RecentFires::new(DEDUP_CAPACITY);
        let undeclared = module_event("sin90", "reminder.due", payload("fire_undeclared"));
        assert!(accept_shared(&mut recent, &undeclared, &table).is_none());
        record_activated(&table, "sin90", Some(&["reminder.due".to_owned()]));
        let accepted = accept_shared(&mut recent, &undeclared, &table).unwrap();
        assert_eq!(accepted.module, "sin90");
        record_activated(&table, "sin90", Some(&[]));
        assert!(
            accept_shared(
                &mut recent,
                &module_event("sin90", "reminder.due", payload("fire_empty")),
                &table,
            )
            .is_none()
        );
        let activated = module_event("widgets", "shift.ended", payload("fire_hot"));
        assert!(accept_shared(&mut recent, &activated, &table).is_none());
        record_activated(&table, "widgets", Some(&["shift.ended".to_owned()]));
        let accepted = accept_shared(&mut recent, &activated, &table).unwrap();
        assert_eq!(accepted.module, "widgets");
        assert_eq!(accepted.kind, "shift.ended");
        assert_eq!(accepted.fire_id, "fire_hot");
    }

    #[test]
    fn the_same_fire_id_from_another_module_is_accepted() {
        let mut table = NotifyTable::default();
        for module in ["alpha", "beta"] {
            table
                .declared
                .insert(module.to_owned(), HashSet::from(["ping".to_owned()]));
        }
        let mut recent = RecentFires::new(DEDUP_CAPACITY);
        let body = payload("fire_same");
        assert!(
            accept(
                &mut recent,
                &module_event("alpha", "ping", body.clone()),
                &table,
            )
            .is_some()
        );
        assert!(
            accept(&mut recent, &module_event("beta", "ping", body), &table,).is_some(),
            "another module's fire with the same id is not a duplicate"
        );
    }

    #[test]
    fn the_same_fire_id_is_accepted_only_once() {
        let mut recent = RecentFires::new(DEDUP_CAPACITY);
        let table = sin90_declared();
        let event = module_event("sin90", "reminder.due", payload("fire_1"));
        assert!(accept(&mut recent, &event, &table).is_some());
        assert!(accept(&mut recent, &event, &table).is_none());
        let other = module_event("sin90", "reminder.due", payload("fire_2"));
        assert!(accept(&mut recent, &other, &table).is_some());
    }

    #[test]
    fn a_malformed_or_unrelated_event_is_not_accepted() {
        let mut recent = RecentFires::new(DEDUP_CAPACITY);
        let table = sin90_declared();
        assert!(
            accept(
                &mut recent,
                &module_event("sin90", "reminder.due", json!({})),
                &table,
            )
            .is_none()
        );
        assert!(
            accept(
                &mut recent,
                &module_event("sin90", "task.transitioned", payload("fire_1")),
                &table,
            )
            .is_none()
        );
    }

    #[test]
    fn the_fire_id_memory_is_bounded_and_forgets_the_oldest() {
        let mut recent = RecentFires::new(2);
        assert!(recent.first_time("m", "a"));
        assert!(recent.first_time("m", "b"));
        assert!(recent.first_time("m", "c"));
        assert_eq!(recent.order.len(), 2);
        assert_eq!(recent.seen.len(), 2);
        assert!(!recent.first_time("m", "c"));
        assert!(recent.first_time("m", "a"), "the oldest id was forgotten");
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
    fn the_speak_body_is_a_speech_out_command_envelope() {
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
                "schema": "speech-out.command/1",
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
        let task = tokio::spawn(run(
            hub.subscribe(),
            Arc::clone(&actions),
            cancel.clone(),
            Arc::new(RwLock::new(sin90_declared())),
        ));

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

    fn attach_speaker(
        registry: &AttachRegistry,
        name: &str,
        provides: &str,
        host_commands: &str,
    ) -> tokio::sync::oneshot::Receiver<Value> {
        use agent24_os_proto::initialize::{Accepted, AttachedAccepted, InitializeResult, Offer};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let manifest = agent24_domain::DomainOsManifest::from_yaml(&format!(
            "name: {name}\nversion: \"1\"\nroute_namespace: /api/v1/{name}\n\
             event_module: {name}\ndata_dir: ~/.agent24/os/{name}/\n\
             impl_kind: attached_process\nhost_commands: [{host_commands}]\nprovides: [{provides}]\n"
        ))
        .unwrap();
        registry.on_change(&agent24_attach::attached::Change::Registered {
            name,
            rotated: false,
            manifest: &manifest,
            manifest_digest: "sha256:deadbeef",
            token_sha256_hex: &"ab".repeat(32),
            token_id: "tok_1",
            disabled: false,
        });
        let (_, generation, methods) = registry
            .commit(&AttachedAccepted {
                module: name.to_owned(),
                token_id: "tok_1".to_owned(),
                accepted: Accepted {
                    id: "1".to_owned(),
                    result: InitializeResult {
                        protocol_version: 1,
                        offer: Offer::none(),
                    },
                },
            })
            .unwrap();
        let (kernel, module) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(kernel);
        let (calls, serve) = agent24_os_proto::attach_mux::serve_attached(
            BufReader::new(reader),
            writer,
            methods,
            Default::default(),
            std::future::pending(),
        );
        tokio::spawn(serve);
        registry
            .attach_kernel_calls(name, &generation, calls, b"ok\n".to_vec())
            .unwrap();
        let (sent, received) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let mut module = BufReader::new(module);
            let mut line = String::new();
            module.read_line(&mut line).await.unwrap();
            line.clear();
            if module.read_line(&mut line).await.unwrap() > 0 {
                let request: Value = serde_json::from_str(&line).unwrap();
                let reply = json!({"jsonrpc": "2.0", "id": request["id"], "result": {}});
                sent.send(request).unwrap();
                module
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        received
    }

    #[derive(Clone, Default)]
    struct SpeechLog(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for SpeechLog {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl SpeechLog {
        fn capture(&self) -> tracing::subscriber::DefaultGuard {
            let log = self.clone();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(move || log.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::DEBUG)
                .finish();
            tracing::subscriber::set_default(subscriber)
        }

        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    #[tokio::test]
    async fn speaking_logs_the_selected_provider_without_reminder_text() {
        let state = crate::server::tests::state().await;
        let actions = SystemActions {
            attach_registry: Arc::clone(&state.attach_registry),
        };
        let mut speaker =
            attach_speaker(&state.attach_registry, "voice", "{id: speech-out}", "speak");
        let log = SpeechLog::default();
        let _guard = log.capture();
        actions.speak(speech_for(&due("喝水", None))).await.unwrap();
        speaker.try_recv().expect("voice must receive the command");
        let output = log.text();
        assert!(output.contains("provider=voice"));
        assert!(!output.contains("喝水"));
    }

    #[tokio::test]
    async fn speak_goes_to_whichever_attached_module_provides_speech_out() {
        let state = crate::server::tests::state().await;
        let actions = SystemActions {
            attach_registry: Arc::clone(&state.attach_registry),
        };
        // Attached and declaring `speak`, but NOT the speech-out capability:
        // providers are found by capability, never by name or by command alone.
        let mut plain = attach_speaker(&state.attach_registry, "plain-mod", "", "speak");
        let mut speaker =
            attach_speaker(&state.attach_registry, "voice", "{id: speech-out}", "speak");
        actions.speak(speech_for(&due("喝水", None))).await.unwrap();
        let request = speaker.try_recv().expect("voice must receive the command");
        assert_eq!(request["params"]["name"], "speak");
        assert_eq!(request["params"]["body"]["schema"], "speech-out.command/1");
        assert_eq!(request["params"]["body"]["payload"]["text"], "提醒：喝水");
        assert!(plain.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_module_declaring_speech_out_without_speak_is_not_a_provider() {
        let state = crate::server::tests::state().await;
        let actions = SystemActions {
            attach_registry: Arc::clone(&state.attach_registry),
        };
        let mut cap_only = attach_speaker(
            &state.attach_registry,
            "cap-only",
            "{id: speech-out}",
            "stop_playback",
        );
        let log = SpeechLog::default();
        let _guard = log.capture();
        let outcome = actions
            .speak(Speech {
                text: "提醒：喝水".to_owned(),
                lang: "zh-CN",
            })
            .await;
        assert_eq!(outcome, Ok(()));
        assert!(cap_only.try_recv().is_err(), "no command may be sent");
        assert!(log.text().contains("speech skipped"));
    }

    #[tokio::test]
    async fn speaking_without_a_provider_logs_a_debug_skip() {
        let state = crate::server::tests::state().await;
        let actions = SystemActions {
            attach_registry: Arc::clone(&state.attach_registry),
        };
        let log = SpeechLog::default();
        let _guard = log.capture();
        let outcome = actions
            .speak(Speech {
                text: "提醒：喝水".to_owned(),
                lang: "zh-CN",
            })
            .await;
        assert_eq!(outcome, Ok(()));
        assert!(log.text().contains("speech skipped"));
    }
}
