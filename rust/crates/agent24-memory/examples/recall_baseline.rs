//! Run from rust/ with cargo run --release -p agent24-memory --example recall_baseline.
//! The parent builds a fresh fixture for each size. Each measurement gets its own process.
use std::error::Error;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

use agent24_memory::KvStore;
use agent24_memory::test_hooks;
use agent24_memory::vector::{EMBED_TEXT_FORMAT, Embedder, HashEmbedder};
use serde_json::json;

const DIMS: usize = 384;
const QUERY: &str = "walnut";
type Result<T> = std::result::Result<T, Box<dyn Error>>;

async fn seed(path: &Path, size: u32) -> Result<()> {
    let kv = KvStore::open(path).await?;
    let pool = test_hooks::pool(&kv);
    let mut tx = pool.begin().await?;
    sqlx::query(
        r#"WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i < ?)
        INSERT INTO mem_assertions (id, scope_owner, scope, subject, predicate, object,
            valid_from, recorded_from, evidence, confidence, modality, writer_version, qualified)
        SELECT printf('fact-%08d', i), 'bench', '{"owner":"bench"}',
            CASE WHEN i % 10 = 0 THEN 'walnut' ELSE 'cedar' END, 'topic', '"sample"',
            '2026-01-01', '2026-01-01', '[]', 1.0, 'said', 'bench', 1 FROM seq"#,
    )
    .bind(size)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO mem_assertions_fts(id,scope_owner,subject,predicate,object,cjk)
        SELECT id,scope_owner,subject,predicate,object,'' FROM mem_assertions",
    )
    .execute(&mut *tx)
    .await?;
    let model = HashEmbedder::new("bench", "1", DIMS);
    for word in [QUERY, "cedar"] {
        let vector = model.embed(word).await?;
        let blob: Vec<u8> = vector.vector.iter().flat_map(|v| v.to_le_bytes()).collect();
        sqlx::query("INSERT INTO mem_embeddings(assertion_id,scope_owner,model_id,revision,dims,normalized,vec,at)
            SELECT id,scope_owner,'bench',?,?,1,?,'2026-01-01' FROM mem_assertions WHERE subject=?")
            .bind(format!("1:{EMBED_TEXT_FORMAT}")).bind(DIMS as i64).bind(blob).bind(word)
            .execute(&mut *tx).await?;
    }
    tx.commit().await?;
    pool.close().await;
    Ok(())
}

async fn measure(path: &Path) -> Result<()> {
    if !path.is_file() || !path.with_extension("fixture").is_file() {
        return Err("missing benchmark fixture".into());
    }
    let kv = KvStore::open(path).await?;
    let rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM mem_assertions WHERE scope_owner='bench'")
            .fetch_one(test_hooks::pool(&kv))
            .await?;
    let model = Arc::new(HashEmbedder::new("bench", "1", DIMS));
    let retriever = test_hooks::hybrid_retriever(&kv, model);
    let mut elapsed = Vec::new();
    let mut expected = Vec::new();
    for run in 0..10 {
        let start = Instant::now();
        let hits = retriever.search(QUERY, "bench", 20).await?;
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        if hits.len() != 20 || !hits.iter().all(|h| h.assertion.subject == QUERY) {
            return Err("unexpected recall result".into());
        }
        let ids: Vec<_> = hits.into_iter().map(|h| h.assertion.id).collect();
        if run == 0 {
            expected = ids;
        } else if ids != expected {
            return Err("unstable recall order".into());
        } else {
            elapsed.push(ms);
        }
    }
    elapsed.sort_by(f64::total_cmp);
    println!(
        "{}",
        json!({"rows":rows, "dimensions":DIMS, "samples_ms":elapsed,
        "median_ms":elapsed[elapsed.len()/2], "top_ids":expected})
    );
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [mode, path] = args.as_slice()
        && mode == "--measure"
    {
        return measure(Path::new(path)).await;
    }
    if !args.is_empty() {
        return Err("run without arguments to create disposable benchmark databases".into());
    }
    for size in [1_000, 10_000, 50_000] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("recall.sqlite");
        seed(&path, size).await?;
        std::fs::write(path.with_extension("fixture"), b"")?;
        let exe = std::env::current_exe()?;
        // On macOS time -l reports peak RSS (bytes) for the query process alone.
        let mut cmd = if cfg!(target_os = "macos") {
            let mut time = Command::new("/usr/bin/time");
            time.arg("-l").arg(exe);
            time
        } else {
            Command::new(exe)
        };
        if !cmd.arg("--measure").arg(path).status()?.success() {
            return Err("measurement failed".into());
        }
    }
    Ok(())
}
