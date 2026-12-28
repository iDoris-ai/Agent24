use super::{Arc, CancellationToken, ModelRouter, Store, scheduler_for};
use agent24_protocol::{ScheduleAction, ScheduleCreate, ScheduleSpec, SessionCreate};
use agent24_scheduler::Scheduler;
use chrono::{Duration, Utc};

fn scheduler(store: &Store) -> Arc<Scheduler> {
    let runs = agent24_agent::RunManager::new(
        store.clone(),
        Arc::new(ModelRouter::with_defaults(vec![])),
        Arc::new(agent24_tools::ToolRegistry::new()),
        Arc::new(crate::events::EventsHub::default()),
        CancellationToken::new(),
    );
    scheduler_for(store.clone(), runs)
}

fn every_minute(session_id: Option<String>) -> ScheduleCreate {
    ScheduleCreate {
        name: "每日简报".into(),
        enabled: true,
        spec: ScheduleSpec::Every { secs: 60 },
        action: ScheduleAction::AgentRun {
            prompt: "汇总消息".into(),
            session_id,
            model_override: None,
            skill_id: None,
        },
        delivery: vec![],
    }
}

#[tokio::test]
async fn three_ticks_share_one_session_named_after_the_schedule() {
    let store = Store::open_memory().await.unwrap();
    let now = Utc::now();
    let task = scheduler(&store)
        .create(every_minute(None), now)
        .await
        .unwrap();
    for minute in 1..=3 {
        // Rebuild the scheduler and run manager between fires.
        let fired = scheduler(&store)
            .tick(now + Duration::minutes(minute))
            .await
            .unwrap();
        assert_eq!(fired, 1);
    }
    let runs = store.list_runs(None).await.unwrap();
    assert_eq!(runs.len(), 3);
    let sessions = store.list_sessions().await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].title, task.name);
    for run in runs {
        assert_eq!(run.schedule_id.as_ref(), Some(&task.id));
        assert_eq!(run.session_id.as_ref(), Some(&sessions[0].id));
    }
}

#[tokio::test]
async fn same_name_schedules_have_separate_sessions() {
    let store = Store::open_memory().await.unwrap();
    let scheduler = scheduler(&store);
    let now = Utc::now();
    let first = scheduler.create(every_minute(None), now).await.unwrap();
    let second = scheduler.create(every_minute(None), now).await.unwrap();
    scheduler.run_now(&first.id, now).await.unwrap();
    scheduler.run_now(&second.id, now).await.unwrap();
    let runs = store.list_runs(None).await.unwrap();
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().all(|run| run.session_id.is_some()));
    assert_ne!(runs[0].session_id, runs[1].session_id);
}

#[tokio::test]
async fn explicit_session_keeps_its_title_and_receives_the_run() {
    let store = Store::open_memory().await.unwrap();
    let session = crate::runs::new_session(
        &store,
        SessionCreate {
            title: "已有对话".into(),
            channel: "desktop".into(),
            workspace_id: None,
        },
    )
    .await
    .unwrap();
    let scheduler = scheduler(&store);
    let now = Utc::now();
    scheduler
        .create(every_minute(Some(session.id.clone())), now)
        .await
        .unwrap();
    assert_eq!(scheduler.tick(now + Duration::minutes(1)).await.unwrap(), 1);
    let runs = store.list_runs(None).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].session_id.as_ref(), Some(&session.id));
    let sessions = store.list_sessions().await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].title, session.title);
}

#[tokio::test]
async fn deleting_a_schedule_preserves_its_session_and_history() {
    let store = Store::open_memory().await.unwrap();
    let scheduler = scheduler(&store);
    let now = Utc::now();
    let task = scheduler.create(every_minute(None), now).await.unwrap();
    scheduler.run_now(&task.id, now).await.unwrap();
    let run = store.list_runs(None).await.unwrap().pop().unwrap();
    let id = run.session_id.expect("a manual fire needs a session");
    scheduler.delete(&task.id).await.unwrap();
    assert!(store.get_schedule(&task.id).await.unwrap().is_none());
    assert_eq!(
        store.get_session(&id).await.unwrap().unwrap().title,
        task.name
    );
    assert_eq!(
        store.get_run(&run.id).await.unwrap().unwrap().session_id,
        Some(id)
    );
}
