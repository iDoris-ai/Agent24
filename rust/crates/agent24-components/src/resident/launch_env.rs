//! `run.env` (COMPONENT-SPEC-v1 甲.5, J-19): the lock's fixed variables with its
//! template variables filled in. Which names and values are allowed is decided when the
//! lock is parsed (`lock::check_run_env`); this only expands them.

use crate::lock::{RUN_ARG_DATA_DIR, RUN_ARG_PORT};
use std::{collections::BTreeMap, ffi::OsString, path::Path};

/// Every `run.env` entry, `{port}` and `{data_dir}` replaced, in name order.
pub(super) fn expand(
    env: &BTreeMap<String, String>,
    port: u16,
    data: &Path,
) -> Vec<(String, OsString)> {
    let port = port.to_string();
    let data = data.to_string_lossy();
    env.iter()
        .map(|(name, value)| {
            (
                name.clone(),
                value
                    .replace(RUN_ARG_PORT, &port)
                    .replace(RUN_ARG_DATA_DIR, &data)
                    .into(),
            )
        })
        .collect()
}
