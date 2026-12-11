//! State inspection uses the existing Go-compatible store and wire schema.
use super::*;

impl DispatchRuntime {
    pub(super) fn state_command(&self, frame: &Frame) -> HandlerResult {
        let store = &self.state_store;
        let args = frame.args.as_ref().and_then(Value::as_object);
        match frame.cmd.as_str() {
            "state.list" => Ok((
                Some(
                    json!({"schema_version":symbrowse_core::state::SCHEMA_VERSION,"states":go_names(store.list().map_err(runtime_error)?)}),
                ),
                Vec::new(),
            )),
            "state.show" => {
                let empty = serde_json::Map::new();
                let name = required_string(args.unwrap_or(&empty), "name")?;
                Ok((
                    Some(
                        serde_json::to_value(store.metadata(name).map_err(runtime_error)?)
                            .map_err(runtime_error)?,
                    ),
                    Vec::new(),
                ))
            }
            "state.clear" => {
                let empty = serde_json::Map::new();
                let name = required_string(args.unwrap_or(&empty), "name")?;
                store.remove(name).map_err(runtime_error)?;
                Ok((Some(json!({"cleared":name})), Vec::new()))
            }
            "state.clean" => {
                let removed = if let Some(days) = args
                    .and_then(|value| value.get("older_than_days"))
                    .and_then(Value::as_i64)
                    .filter(|days| *days > 0)
                {
                    store
                        .clean_older_than_at(
                            time::Duration::days(days),
                            time::OffsetDateTime::now_utc(),
                        )
                        .map_err(runtime_error)?
                } else {
                    store
                        .clean_at(time::OffsetDateTime::now_utc())
                        .map_err(runtime_error)?
                };
                Ok((Some(json!({"removed":go_names(removed)})), Vec::new()))
            }
            _ => unreachable!(),
        }
    }

    /// `state.check` (#1548): cookie-metadata signed-in verdict for one origin.
    ///
    /// With `name` the verdict is computed from the saved state file; without
    /// it the live CDP cookie store of the session is read through
    /// `Network.getCookies`. Neither path navigates, and no cookie value leaves
    /// this function — only names, counts and expiries do.
    pub(super) async fn state_check(
        &self,
        frame: &Frame,
        operation: &OperationContext,
    ) -> HandlerResult {
        let args = object_args(frame)?;
        let origin = required_string(args, "origin")?;
        let name = args
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let (state_name, cookies) = if name.is_empty() {
            let page = self.ensure_browser(operation).await?;
            let raw = page.cookies().await.map_err(runtime_error)?;
            (None, cookies_from_cdp(&raw))
        } else {
            let state = self.state_store.load(name).map_err(runtime_error)?;
            let cookies: Vec<symbrowse_core::state::Cookie> = state
                .origins
                .values()
                .flat_map(|entry| entry.cookies.iter().cloned())
                .collect();
            (Some(state.name), cookies)
        };
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let mut check =
            symbrowse_core::state_check::check(origin, &cookies, now).map_err(|message| {
                DaemonError {
                    code: codes::MALFORMED_REQUEST.into(),
                    message,
                    ..Default::default()
                }
            })?;
        check.state = state_name;
        Ok((
            Some(serde_json::to_value(check).map_err(runtime_error)?),
            Vec::new(),
        ))
    }
}

/// Maps the `Network.getCookies` payload onto the state cookie shape. Only the
/// metadata the verdict needs is kept; the value stays in memory and is never
/// copied into the report.
fn cookies_from_cdp(raw: &Value) -> Vec<symbrowse_core::state::Cookie> {
    let items = raw
        .get("cookies")
        .and_then(Value::as_array)
        .or_else(|| raw.as_array())
        .cloned()
        .unwrap_or_default();
    items
        .iter()
        .filter_map(|item| {
            let name = item.get("name").and_then(Value::as_str)?;
            let object = item.as_object();
            let text = |key: &str| {
                object
                    .and_then(|object| object.get(key))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            let flag = |key: &str| {
                object
                    .and_then(|object| object.get(key))
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            };
            Some(symbrowse_core::state::Cookie {
                name: name.to_owned(),
                value: text("value"),
                domain: text("domain"),
                path: text("path"),
                expires: object
                    .and_then(|object| object.get("expires"))
                    .and_then(Value::as_f64)
                    .unwrap_or(-1.0),
                size: object
                    .and_then(|object| object.get("size"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
                http_only: flag("httpOnly") || flag("http_only"),
                secure: flag("secure"),
                session: flag("session"),
                same_site: {
                    let camel = text("sameSite");
                    if camel.is_empty() {
                        text("same_site")
                    } else {
                        camel
                    }
                },
            })
        })
        .collect()
}

fn go_names(names: Vec<String>) -> Option<Vec<String>> {
    if names.is_empty() { None } else { Some(names) }
}
