//! Terminal events travel directly from the authenticated connection to
//! Android. They do not depend on the WebView being scheduled in background.
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope<'a> {
    event_name: &'a str,
    #[serde(borrow)]
    payload: Terminal<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Terminal<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    run_id: &'a str,
    session_id: &'a str,
}

fn terminal(raw: &str) -> Option<Terminal<'_>> {
    // Avoid decoding the high-volume delta events. Only the event tag and
    // identifiers cross the bridge, never the transcript or error details.
    if !["\"done\"", "\"cancelled\"", "\"error\""].iter().any(|tag| raw.contains(tag)) {
        return None;
    }
    let event: Envelope<'_> = serde_json::from_str(raw).ok()?;
    let task = event.payload;
    (event.event_name == "stream-event"
        && matches!(task.kind, "done" | "cancelled" | "error")
        && (1..=512).contains(&task.run_id.len())
        && (1..=256).contains(&task.session_id.len()))
        .then_some(task)
}

#[cfg(target_os = "android")]
pub use android::*;

#[cfg(target_os = "android")]
mod android {
    use serde_json::{json, Value};
    use std::sync::{atomic::{AtomicU64, Ordering}, Mutex};
    use tauri::{plugin::{PluginHandle, TauriPlugin}, AppHandle, Manager, Wry};
    use tokio::sync::mpsc;

    struct Native(PluginHandle<Wry>);

    pub fn plugin() -> TauriPlugin<Wry> {
        tauri::plugin::Builder::new("task-alerts")
            .setup(|app, api| {
                let handle = api.register_android_plugin("com.locus.remote", "TaskAlertsPlugin")?;
                app.manage(Native(handle));
                Ok(())
            })
            .build()
    }

    pub async fn show_settings(app: &AppHandle) -> Result<(), String> {
        let handle = app.state::<Native>().0.clone();
        handle.run_mobile_plugin_async::<Value>("settings", json!({})).await
            .map(|_| ()).map_err(|e| e.to_string())
    }

    pub struct Monitor(Mutex<Option<mpsc::Sender<Value>>>);

    impl Monitor {
        pub fn start(app: &AppHandle, desktop: &str) -> Self {
            static NEXT_LINK: AtomicU64 = AtomicU64::new(1);
            let link = NEXT_LINK.fetch_add(1, Ordering::Relaxed);
            let handle = app.state::<Native>().0.clone();
            let (tx, mut rx) = mpsc::channel::<Value>(64);
            let start = json!({"link": link, "desktop": desktop});
            tauri::async_runtime::spawn(async move {
                // Keep native IPC off the socket loop and preserve event order.
                if let Err(e) = handle.run_mobile_plugin_async::<Value>("begin", start).await {
                    eprintln!("[alerts] cannot start monitor: {e}");
                    return;
                }
                while let Some(mut task) = rx.recv().await {
                    task["link"] = json!(link);
                    if let Err(e) = handle.run_mobile_plugin_async::<Value>("terminal", task).await {
                        eprintln!("[alerts] notification failed: {e}");
                    }
                }
                let _ = handle.run_mobile_plugin_async::<Value>("end", json!({"link":link})).await;
            });
            Self(Mutex::new(Some(tx)))
        }

        pub fn on_event(&self, raw: &str) {
            let Some(task) = super::terminal(raw) else { return };
            if let Some(tx) = self.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                let _ = tx.try_send(json!({
                    "kind": task.kind, "run": task.run_id, "session": task.session_id
                }));
            }
        }

        pub fn close(&self) {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_terminal_session_stream_events() {
        for kind in ["done", "cancelled", "error", "textDelta", "runStart", "toolCallDone"] {
            let raw = serde_json::json!({
                "eventName":"stream-event",
                "payload":{"type":kind, "runId":"r", "sessionId":"s", "fullText":"done"}
            }).to_string();
            let event = terminal(&raw);
            assert_eq!(event.is_some(), matches!(kind, "done" | "cancelled" | "error"));
            assert!(terminal(&raw.replace("stream-event", "other")).is_none());
            assert!(terminal(&raw.replace("\"runId\"", "\"missing\"")).is_none());
        }
        assert!(terminal("bad frame").is_none());
    }
}
