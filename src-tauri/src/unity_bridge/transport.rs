use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;

use super::{get_native_pipe_name, native_bridge_enabled, PipeResponse};

#[cfg(any(windows, target_os = "macos"))]
#[path = "transport/requests.rs"]
mod requests;

// ── Native broker transport ────────────────────────────────────

#[cfg(any(windows, target_os = "macos"))]
mod client {
    use super::requests::PendingRequests;
    use super::*;
    use serde::Serialize;
    use std::{
        collections::HashMap,
        sync::{
            atomic::{AtomicU64, Ordering},
            OnceLock,
        },
    };
    use tauri::AppHandle;
    #[cfg(windows)]
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient as BrokerStream};
    #[cfg(target_os = "macos")]
    use tokio::net::UnixStream as BrokerStream;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf},
        sync::oneshot,
    };

    /// Wire envelope shared with every native broker host.
    use locus_native_protocol::envelope::PipeEnvelope;

    struct UnityPipeConnection {
        project_key: String,
        pipe_name: String,
        writer: Mutex<Option<WriteHalf<BrokerStream>>>,
        pending: Mutex<PendingRequests>,
        reader_abort: Mutex<Option<tokio::task::AbortHandle>>,
    }

    struct PendingRequestGuard {
        conn: Arc<UnityPipeConnection>,
        request_id: String,
        armed: bool,
    }

    impl PendingRequestGuard {
        fn new(conn: Arc<UnityPipeConnection>, request_id: String) -> Self {
            Self {
                conn,
                request_id,
                armed: true,
            }
        }

        fn disarm(&mut self) {
            self.armed = false;
        }
    }

    impl Drop for PendingRequestGuard {
        fn drop(&mut self) {
            if !self.armed {
                return;
            }
            let conn = self.conn.clone();
            let request_id = self.request_id.clone();
            tokio::spawn(async move {
                conn.pending.lock().await.remove(&request_id);
            });
        }
    }

    static CONNECTIONS: OnceLock<Mutex<HashMap<String, Arc<UnityPipeConnection>>>> =
        OnceLock::new();
    static CONNECTION_ATTEMPT_LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> =
        OnceLock::new();
    static ACTIVE_CONNECTIONS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    static SERVICE_EVENT_SCOPES: OnceLock<
        std::sync::RwLock<HashMap<String, crate::workspace_service::event::WorkspaceEventScope>>,
    > = OnceLock::new();
    static EVENT_APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
    static REQUEST_SEQ: AtomicU64 = AtomicU64::new(1);
    const PIPE_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
    const BROKER_REQUEST_ACCEPTED_EVENT: &str = "locus-request-accepted";

    pub(super) fn set_event_app_handle(app_handle: AppHandle) {
        let _ = EVENT_APP_HANDLE.set(app_handle);
    }

    fn connections() -> &'static Mutex<HashMap<String, Arc<UnityPipeConnection>>> {
        CONNECTIONS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn connection_attempt_locks() -> &'static Mutex<HashMap<String, Arc<Mutex<()>>>> {
        CONNECTION_ATTEMPT_LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    async fn connection_attempt_lock(pipe_name: &str) -> Arc<Mutex<()>> {
        let mut locks = connection_attempt_locks().lock().await;
        locks
            .entry(pipe_name.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    fn active_connections() -> &'static Mutex<HashMap<String, String>> {
        ACTIVE_CONNECTIONS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn service_event_scopes() -> &'static std::sync::RwLock<
        HashMap<String, crate::workspace_service::event::WorkspaceEventScope>,
    > {
        SERVICE_EVENT_SCOPES.get_or_init(|| std::sync::RwLock::new(HashMap::new()))
    }

    pub(super) fn set_service_event_scope(
        project_path: &str,
        scope: Option<crate::workspace_service::event::WorkspaceEventScope>,
    ) {
        let key = project_connection_key(project_path);
        if let Ok(mut scopes) = service_event_scopes().write() {
            if let Some(scope) = scope {
                scopes.insert(key, scope);
            } else {
                scopes.remove(&key);
            }
        }
    }

    /// Publish an app-wide (unscoped) event to every renderer.
    pub(super) fn emit_app_event<T: Serialize + Clone>(event_name: &str, payload: T) -> bool {
        use tauri::Emitter;
        EVENT_APP_HANDLE
            .get()
            .is_some_and(|app_handle| app_handle.emit(event_name, payload).is_ok())
    }

    /// Publish a scoped workspace event for the project's live Unity service.
    /// `false` while the project has no service scope or the scope is stale.
    pub(super) fn emit_project_event<T: Serialize + Clone>(
        project_path: &str,
        event_name: &str,
        payload: T,
    ) -> bool {
        let Some(app_handle) = EVENT_APP_HANDLE.get() else {
            return false;
        };
        let Some(scope) = service_event_scope(&project_connection_key(project_path)) else {
            return false;
        };
        matches!(
            crate::workspace_service::event::emit_for_workspace_scope(
                app_handle, &scope, event_name, payload,
            ),
            crate::workspace_service::event::WorkspaceEventPublishOutcome::PublishedScoped
        )
    }

    fn service_event_scope(
        project_key: &str,
    ) -> Option<crate::workspace_service::event::WorkspaceEventScope> {
        service_event_scopes()
            .read()
            .ok()
            .and_then(|scopes| scopes.get(project_key).cloned())
    }

    fn project_connection_key(project_path: &str) -> String {
        let trimmed = project_path
            .strip_prefix(r"\\?\")
            .unwrap_or(project_path)
            .trim();
        let mut value = trimmed.replace('/', "\\");
        while value.ends_with('\\') && value.len() > 3 {
            value.pop();
        }
        value.to_ascii_lowercase()
    }

    /// Unique across Locus processes: several clients may share one broker
    /// (multi-client), and it routes completions by request id.
    fn next_request_id() -> String {
        format!(
            "req-{}-{}",
            std::process::id(),
            REQUEST_SEQ.fetch_add(1, Ordering::Relaxed)
        )
    }

    #[cfg(target_os = "macos")]
    async fn open_client_with_retry(
        pipe_name: &str,
        _max_retries: u32,
    ) -> Result<BrokerStream, String> {
        let path = locus_native_protocol::unix_socket::path(pipe_name).map_err(|e| e.to_string())?;
        BrokerStream::connect(&path)
            .await
            .map_err(|e| format!("Failed to connect to Unity Editor ({}): {e}", path.display()))
    }

    #[cfg(windows)]
    async fn open_client_with_retry(
        pipe_name: &str,
        max_retries: u32,
    ) -> Result<BrokerStream, String> {
        const ERROR_PIPE_BUSY: i32 = 231;
        let max_retries = max_retries.max(1);

        let mut last_err = String::new();

        for attempt in 0..max_retries {
            match ClientOptions::new().open(pipe_name) {
                Ok(client) => return Ok(client),
                Err(e)
                    if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempt + 1 < max_retries =>
                {
                    last_err = format!("Failed to connect to Unity Editor ({}): {}", pipe_name, e);
                    let delay_ms = (100 * (attempt as u64 + 1)).min(1_000);
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                Err(e) => {
                    return Err(format!(
                        "Failed to connect to Unity Editor ({}): {}",
                        pipe_name, e
                    ));
                }
            }
        }

        Err(last_err)
    }

    async fn remove_connection_if_same(pipe_name: &str, conn: &Arc<UnityPipeConnection>) {
        let mut map = connections().lock().await;
        if map
            .get(pipe_name)
            .map(|existing| Arc::ptr_eq(existing, conn))
            .unwrap_or(false)
        {
            map.remove(pipe_name);
        }
        drop(map);
        remove_active_connection_if_same(conn).await;
    }

    async fn mark_active_connection(conn: &Arc<UnityPipeConnection>) {
        let mut map = active_connections().lock().await;
        map.insert(conn.project_key.clone(), conn.pipe_name.clone());
    }

    async fn remove_active_connection_if_same(conn: &Arc<UnityPipeConnection>) {
        let mut map = active_connections().lock().await;
        if map
            .get(&conn.project_key)
            .map(|pipe_name| pipe_name == &conn.pipe_name)
            .unwrap_or(false)
        {
            map.remove(&conn.project_key);
        }
    }

    async fn is_active_connection(conn: &Arc<UnityPipeConnection>) -> bool {
        let map = active_connections().lock().await;
        map.get(&conn.project_key)
            .map(|pipe_name| pipe_name == &conn.pipe_name)
            .unwrap_or(true)
    }

    async fn fail_all_pending(conn: &Arc<UnityPipeConnection>, reason: String) {
        conn.pending.lock().await.fail_all(&reason);
    }

    async fn close_connection(conn: &Arc<UnityPipeConnection>, reason: String) {
        fail_all_pending(conn, reason).await;

        if let Some(abort) = conn.reader_abort.lock().await.take() {
            abort.abort();
        }

        match conn.writer.try_lock() {
            Ok(mut writer) => {
                if let Some(mut writer) = writer.take() {
                    let _ = writer.shutdown().await;
                }
            }
            Err(_) => {
                let conn = conn.clone();
                tokio::spawn(async move {
                    let mut writer = conn.writer.lock().await;
                    if let Some(mut writer) = writer.take() {
                        let _ = writer.shutdown().await;
                    }
                });
            }
        }
    }

    fn unsolicited_payload(env: &PipeEnvelope) -> serde_json::Value {
        if let Some(message) = env.message.as_deref() {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(message) {
                return value;
            }
        }

        serde_json::json!({
            "message": env.message,
            "error": env.error
        })
    }

    fn handle_unsolicited_message(project_key: &str, env: &PipeEnvelope) {
        let event_name = env.kind.trim();
        if event_name.is_empty() {
            eprintln!(
                "[Locus] unsolicited Unity message missing type: message={:?}, error={:?}",
                env.message, env.error
            );
            return;
        }

        if let Some(app_handle) = EVENT_APP_HANDLE.get() {
            let payload = unsolicited_payload(env);
            let Some(scope) = service_event_scope(project_key) else {
                tracing::debug!(
                    log_module = "Locus",
                    "dropping unsolicited Unity event without a live service scope: project={}, type={}",
                    project_key,
                    event_name
                );
                return;
            };
            let outcome = crate::workspace_service::event::emit_for_workspace_scope(
                app_handle, &scope, event_name, payload,
            );
            let _ = outcome;
            return;
        }

        tracing::debug!(
            log_module = "Locus",
            "unsolicited Unity message without app handle: type={}, message={:?}, error={:?}",
            env.kind,
            env.message,
            env.error
        );
    }

    fn broker_accepted_request_id(env: &PipeEnvelope) -> Option<String> {
        if env.kind != BROKER_REQUEST_ACCEPTED_EVENT {
            return None;
        }
        let message = env.message.as_deref()?;
        serde_json::from_str::<serde_json::Value>(message)
            .ok()?
            .get("requestId")?
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    }

    async fn reader_loop(conn: Arc<UnityPipeConnection>, reader: ReadHalf<BrokerStream>) {
        let pipe_name = conn.pipe_name.clone();
        let mut reader = BufReader::new(reader);
        let mut line = String::new();

        loop {
            line.clear();

            let n = match reader.read_line(&mut line).await {
                Ok(n) => n,
                Err(e) => {
                    eprintln!("[Locus] pipe read error ({}): {}", pipe_name, e);
                    break;
                }
            };

            if n == 0 {
                eprintln!("[Locus] pipe disconnected: {}", pipe_name);
                break;
            }

            let trimmed = line.trim().trim_start_matches('\u{FEFF}');
            if trimmed.is_empty() {
                continue;
            }

            let env: PipeEnvelope = match serde_json::from_str(trimmed) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!(
                        "[Locus] failed to parse pipe message ({}): {} | raw={}",
                        pipe_name, e, trimmed
                    );
                    continue;
                }
            };

            if env.kind == BROKER_REQUEST_ACCEPTED_EVENT {
                if let Some(request_id) = broker_accepted_request_id(&env) {
                    if !conn.pending.lock().await.accept(&request_id) {
                        tracing::debug!(
                            log_module = "Locus",
                            "received broker acceptance for untracked request id: {} (pipe: {})",
                            request_id,
                            pipe_name
                        );
                    }
                } else {
                    eprintln!("[Locus] malformed broker request acceptance: {}", trimmed);
                }
                continue;
            }

            let reply_to = env
                .reply_to
                .clone()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty());

            if let Some(reply_to) = reply_to {
                if !conn.pending.lock().await.resolve(&reply_to, Ok(env)) {
                    eprintln!(
                        "[Locus] received response for unknown request id: {}",
                        reply_to
                    );
                }
            } else {
                if is_active_connection(&conn).await {
                    handle_unsolicited_message(&conn.project_key, &env);
                } else {
                    tracing::debug!(
                        log_module = "Locus",
                        "dropping unsolicited Unity message from inactive pipe: {}",
                        conn.pipe_name
                    );
                }
            }
        }

        remove_connection_if_same(&pipe_name, &conn).await;
        fail_all_pending(&conn, format!("Unity pipe disconnected: {}", pipe_name)).await;
    }

    const NATIVE_CONNECT_RETRIES: u32 = 3;

    async fn connect_pipe(
        project_key: String,
        pipe_name: String,
        max_retries: u32,
    ) -> Result<Arc<UnityPipeConnection>, String> {
        // Opening a Windows named-pipe client is not idempotent while the
        // broker serves a single instance. Without this per-pipe single-flight,
        // concurrent first requests can all observe an empty cache; one opens
        // the broker connection while the others receive ERROR_PIPE_BUSY and
        // incorrectly report the editor as disconnected. Recheck the cache
        // after acquiring the attempt lock so every waiter reuses the winner.
        let attempt_lock = connection_attempt_lock(&pipe_name).await;
        let _attempt_guard = attempt_lock.lock().await;
        {
            let map = connections().lock().await;
            if let Some(conn) = map.get(&pipe_name) {
                return Ok(conn.clone());
            }
        }

        let client = open_client_with_retry(&pipe_name, max_retries).await?;
        let (reader, writer) = tokio::io::split(client);

        let new_conn = Arc::new(UnityPipeConnection {
            project_key,
            pipe_name: pipe_name.clone(),
            writer: Mutex::new(Some(writer)),
            pending: Mutex::new(PendingRequests::default()),
            reader_abort: Mutex::new(None),
        });

        {
            let mut map = connections().lock().await;
            if let Some(existing) = map.get(&pipe_name) {
                return Ok(existing.clone());
            }
            map.insert(pipe_name.clone(), new_conn.clone());
        }

        let reader_task = tokio::spawn(reader_loop(new_conn.clone(), reader));
        *new_conn.reader_abort.lock().await = Some(reader_task.abort_handle());
        tokio::spawn(reply_watchdog(Arc::downgrade(&new_conn)));
        Ok(new_conn)
    }

    /// Native-only: all desktop Unity traffic goes through the broker pipe
    /// served by `locus_unity_native`, so a missing broker is surfaced as a
    /// connection error.
    async fn get_or_connect(project_path: &str) -> Result<Arc<UnityPipeConnection>, String> {
        let project_key = project_connection_key(project_path);
        if !native_bridge_enabled() {
            return Err("Unity native broker is disabled".to_string());
        }

        let conn = connect_pipe(
            project_key,
            get_native_pipe_name(project_path),
            NATIVE_CONNECT_RETRIES,
        )
        .await?;
        mark_active_connection(&conn).await;
        Ok(conn)
    }

    async fn send_message_inner(
        project_path: &str,
        msg_type: &str,
        message: &str,
        timeout: Option<Duration>,
        acceptance_tx: Option<oneshot::Sender<()>>,
    ) -> Result<PipeResponse, String> {
        if let Err(error) = super::super::dialog::ensure_project_observed(project_path).await {
            eprintln!("[Locus] Unity modal dialog observation could not be refreshed: {error}");
        }
        let requires_main_thread =
            super::super::dialog::message_requires_unity_main_thread(msg_type);
        // Subscribe before the preflight snapshot. If a dialog is published
        // between these two operations, the snapshot observes it; if it is
        // published afterwards, the watch receiver retains the new revision.
        // This closes the detection race without adding another window scan.
        let mut dialog_events = super::super::dialog::subscribe();
        if requires_main_thread {
            if let Some(error) = super::super::dialog::blocked_error(project_path, "not_sent", None)
            {
                return Err(error);
            }
        }
        let trace_exit_play_mode = msg_type == "exit_play_mode";
        if trace_exit_play_mode {
            tracing::info!(log_module = "Locus", "exit_play_mode transport: connecting");
        }
        let conn = get_or_connect(project_path).await?;
        if trace_exit_play_mode {
            tracing::info!(log_module = "Locus", "exit_play_mode transport: connected");
        }
        let request_id = next_request_id();

        let env = PipeEnvelope {
            id: Some(request_id.clone()),
            reply_to: None,
            kind: msg_type.to_string(),
            ok: None,
            message: Some(message.to_string()),
            error: None,
            process_id: None,
            process_path: None,
        };

        let json =
            serde_json::to_string(&env).map_err(|e| format!("Serialization failed: {}", e))?;

        let (tx, mut response_rx) = oneshot::channel();
        {
            let mut pending = conn.pending.lock().await;
            pending.insert(request_id.clone(), tx, acceptance_tx);
        }
        let mut pending_guard = PendingRequestGuard::new(conn.clone(), request_id.clone());
        if trace_exit_play_mode {
            tracing::info!(
                log_module = "Locus",
                "exit_play_mode transport: writing request"
            );
        }

        let write_result = tokio::time::timeout(PIPE_WRITE_TIMEOUT, async {
            let mut writer_guard = conn.writer.lock().await;
            let writer = writer_guard
                .as_mut()
                .ok_or_else(|| "Unity pipe connection is closing".to_string())?;
            writer
                .write_all(json.as_bytes())
                .await
                .map_err(|e| format!("Pipe write failed: {}", e))?;
            writer
                .write_all(b"\n")
                .await
                .map_err(|e| format!("Newline write failed: {}", e))?;
            writer
                .flush()
                .await
                .map_err(|e| format!("Pipe flush failed: {}", e))
        })
        .await
        .unwrap_or_else(|_| Err("Unity pipe write timed out".to_string()));

        if let Err(err) = write_result {
            {
                let mut pending = conn.pending.lock().await;
                pending.remove(&request_id);
            }
            pending_guard.disarm();
            remove_connection_if_same(&conn.pipe_name, &conn).await;
            close_connection(&conn, err.clone()).await;
            return Err(err);
        }
        if trace_exit_play_mode {
            tracing::info!(
                log_module = "Locus",
                "exit_play_mode transport: request written"
            );
        }

        let rx = async {
            loop {
                tokio::select! {
                    response = &mut response_rx => {
                        return match response {
                            Ok(Ok(env)) => Ok(env),
                            Ok(Err(error)) => Err(error),
                            Err(_) => Err("Unity response failed: response channel closed".to_string()),
                        };
                    }
                    changed = dialog_events.changed(), if requires_main_thread => {
                        if changed.is_err() {
                            continue;
                        }
                        if let Some(error) = super::super::dialog::blocked_error(
                            project_path,
                            "unknown",
                            Some(&request_id),
                        ) {
                            return Err(error);
                        }
                    }
                }
            }
        };
        tokio::pin!(rx);

        let env = if let Some(timeout) = timeout {
            if trace_exit_play_mode {
                tracing::info!(
                    log_module = "Locus",
                    "exit_play_mode transport: awaiting response"
                );
            }
            match tokio::time::timeout(timeout, &mut rx).await {
                Ok(Ok(env)) => env,
                Ok(Err(error)) => return Err(error),
                Err(_) => {
                    let err = "Unity response timed out".to_string();
                    let mut pending = conn.pending.lock().await;
                    pending.remove(&request_id);
                    pending_guard.disarm();
                    return Err(err);
                }
            }
        } else {
            match rx.await {
                Ok(env) => env,
                Err(error) => return Err(error),
            }
        };
        pending_guard.disarm();
        if trace_exit_play_mode {
            tracing::info!(
                log_module = "Locus",
                "exit_play_mode transport: response received"
            );
        }

        Ok(PipeResponse {
            ok: env.ok.unwrap_or(false),
            error: env.error,
            message: env.message,
            process_id: env.process_id.filter(|id| *id > 0),
            process_path: env
                .process_path
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty()),
        })
    }

    /// Best-effort send for progress polls riding on a connection that has a
    /// request in flight. The execute loop polls progress from the same task
    /// that drives the in-flight send future inside a `select!` handler, so
    /// awaiting the writer lock here deadlocks until the write timeout (the
    /// suspended send future holds the guard and is never polled while the
    /// handler runs) and then tears down the connection under the in-flight
    /// request. Instead: returns `Ok(None)` when the writer is busy so the
    /// caller skips this poll, and on response timeout drops only its own
    /// pending entry — the connection and other pending requests stay up.
    /// Only a write that fails after acquiring the writer (possible partial
    /// frame) closes the connection, matching `send_message_inner`.
    pub async fn send_message_if_writer_free(
        project_path: &str,
        msg_type: &str,
        message: &str,
        response_timeout: Duration,
    ) -> Result<Option<PipeResponse>, String> {
        let conn = match tokio::time::timeout(response_timeout, get_or_connect(project_path)).await
        {
            Ok(result) => result?,
            Err(_) => return Err("Unity pipe connect timed out".to_string()),
        };

        let writer_guard = match conn.writer.try_lock() {
            Ok(guard) => guard,
            Err(_) => return Ok(None),
        };
        send_with_writer(&conn, writer_guard, msg_type, message, response_timeout)
            .await
            .map(Some)
    }

    /// Request on one connection, waiting at most `timeout` for the writer
    /// and as long again for the reply. For background tasks that do not
    /// drive another request on this connection.
    async fn request_on_connection(
        conn: &Arc<UnityPipeConnection>,
        msg_type: &str,
        message: &str,
        timeout: Duration,
    ) -> Result<PipeResponse, String> {
        let writer_guard = tokio::time::timeout(timeout, conn.writer.lock())
            .await
            .map_err(|_| "Unity pipe writer busy".to_string())?;
        send_with_writer(conn, writer_guard, msg_type, message, timeout).await
    }

    /// Write one request with the writer already held, release it, and wait
    /// for the reply. Only a write that fails after acquiring the writer
    /// (possible partial frame) closes the connection.
    async fn send_with_writer(
        conn: &Arc<UnityPipeConnection>,
        mut writer_guard: tokio::sync::MutexGuard<'_, Option<WriteHalf<BrokerStream>>>,
        msg_type: &str,
        message: &str,
        response_timeout: Duration,
    ) -> Result<PipeResponse, String> {
        let request_id = next_request_id();
        let env = PipeEnvelope {
            id: Some(request_id.clone()),
            reply_to: None,
            kind: msg_type.to_string(),
            ok: None,
            message: Some(message.to_string()),
            error: None,
            process_id: None,
            process_path: None,
        };

        let mut frame =
            serde_json::to_vec(&env).map_err(|e| format!("Serialization failed: {}", e))?;
        frame.push(b'\n');

        let (tx, rx) = oneshot::channel();
        {
            let mut pending = conn.pending.lock().await;
            pending.insert(request_id.clone(), tx, None);
        }
        let mut pending_guard = PendingRequestGuard::new(conn.clone(), request_id.clone());

        let write_timeout = PIPE_WRITE_TIMEOUT.min(response_timeout);
        let write_result = tokio::time::timeout(write_timeout, async {
            let writer = writer_guard
                .as_mut()
                .ok_or_else(|| "Unity pipe connection is closing".to_string())?;
            writer
                .write_all(&frame)
                .await
                .map_err(|e| format!("Pipe write failed: {}", e))?;
            writer
                .flush()
                .await
                .map_err(|e| format!("Pipe flush failed: {}", e))
        })
        .await
        .unwrap_or_else(|_| Err("Unity pipe write timed out".to_string()));

        // Release the writer before waiting on the response so the main
        // request's own writes are never queued behind this poll.
        drop(writer_guard);

        if let Err(err) = write_result {
            {
                let mut pending = conn.pending.lock().await;
                pending.remove(&request_id);
            }
            pending_guard.disarm();
            remove_connection_if_same(&conn.pipe_name, &conn).await;
            close_connection(&conn, err.clone()).await;
            return Err(err);
        }

        let env = match tokio::time::timeout(response_timeout, rx).await {
            Ok(Ok(Ok(env))) => env,
            Ok(Ok(Err(e))) => return Err(e),
            Ok(Err(_)) => return Err("Unity response failed: response channel closed".to_string()),
            Err(_) => {
                let mut pending = conn.pending.lock().await;
                pending.remove(&request_id);
                pending_guard.disarm();
                return Err("Unity response timed out".to_string());
            }
        };
        pending_guard.disarm();

        Ok(PipeResponse {
            ok: env.ok.unwrap_or(false),
            error: env.error,
            message: env.message,
            process_id: env.process_id.filter(|id| *id > 0),
            process_path: env
                .process_path
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty()),
        })
    }

    #[cfg(not(test))]
    const REPLY_WATCH_INTERVAL: Duration = Duration::from_secs(10);
    #[cfg(test)]
    const REPLY_WATCH_INTERVAL: Duration = Duration::from_millis(50);
    /// Requests waiting less than this are never checked.
    #[cfg(not(test))]
    const REPLY_WATCH_MIN_AGE: Duration = Duration::from_secs(15);
    #[cfg(test)]
    const REPLY_WATCH_MIN_AGE: Duration = Duration::from_millis(100);
    const REPLY_WATCH_QUERY_TIMEOUT: Duration = Duration::from_secs(5);

    /// Fails requests whose reply the broker already sent but that never
    /// arrived, so a lost frame becomes an error (an execution then reattaches
    /// by execution id) instead of a wait that never ends. Brokers without
    /// `broker_request_state_v1` are not checked.
    async fn reply_watchdog(conn: std::sync::Weak<UnityPipeConnection>) {
        use locus_native_protocol::{capabilities, envelope::REQUEST_STATE_REQUEST};

        let mut supported: Option<bool> = None;
        let mut lost_replies = requests::LostReplies::default();
        let mut tick = tokio::time::interval_at(
            tokio::time::Instant::now() + REPLY_WATCH_INTERVAL,
            REPLY_WATCH_INTERVAL,
        );
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let Some(conn) = conn.upgrade() else {
                return;
            };
            if conn.writer.try_lock().is_ok_and(|writer| writer.is_none()) {
                return;
            }
            let waiting = conn
                .pending
                .lock()
                .await
                .waiting_longer_than(REPLY_WATCH_MIN_AGE);
            if waiting.is_empty() {
                lost_replies.clear();
                continue;
            }
            if supported.is_none() {
                supported = match request_on_connection(
                    &conn,
                    "bridge_capabilities",
                    "",
                    REPLY_WATCH_QUERY_TIMEOUT,
                )
                .await
                {
                    Ok(resp) => Some(
                        resp.ok
                            && resp
                                .message
                                .as_deref()
                                .unwrap_or_default()
                                .split(',')
                                .any(|cap| cap.trim() == capabilities::REQUEST_STATE_V1),
                    ),
                    Err(_) => None,
                };
            }
            if supported != Some(true) {
                continue;
            }
            let query = serde_json::to_string(&waiting).unwrap_or_else(|_| "[]".to_string());
            let Ok(resp) = request_on_connection(
                &conn,
                REQUEST_STATE_REQUEST,
                &query,
                REPLY_WATCH_QUERY_TIMEOUT,
            )
            .await
            else {
                continue;
            };
            let Some(states) = resp
                .ok
                .then_some(resp.message)
                .flatten()
                .and_then(|message| serde_json::from_str::<serde_json::Value>(&message).ok())
                .and_then(|value| value.as_object().cloned())
            else {
                continue;
            };
            let mut pending = conn.pending.lock().await;
            let still_pending = waiting
                .into_iter()
                .filter(|id| pending.contains(id))
                .collect::<Vec<_>>();
            for id in lost_replies.observe(&still_pending, &states) {
                eprintln!(
                    "[Locus] Unity reply lost: the native broker finished request {} on {} but its reply never arrived; failing the request",
                    id, conn.pipe_name
                );
                pending.fail(
                    &id,
                    &format!("Unity response lost: the native broker finished request {id} but its reply never arrived"),
                );
            }
        }
    }

    pub async fn send_message_with_timeout(
        project_path: &str,
        msg_type: &str,
        message: &str,
        timeout: Duration,
    ) -> Result<PipeResponse, String> {
        let result = tokio::time::timeout(
            timeout,
            send_message_inner(project_path, msg_type, message, Some(timeout), None),
        )
        .await
        .map_err(|_| "Unity request timed out".to_string())?;
        if msg_type == "exit_play_mode" && result.is_err() {
            tracing::info!(
                log_module = "Locus",
                "exit_play_mode transport: request returned error"
            );
        }
        result
    }

    pub async fn send_message_without_timeout(
        project_path: &str,
        msg_type: &str,
        message: &str,
    ) -> Result<PipeResponse, String> {
        send_message_inner(project_path, msg_type, message, None, None).await
    }

    pub async fn send_message_without_timeout_with_acceptance(
        project_path: &str,
        msg_type: &str,
        message: &str,
        acceptance_tx: oneshot::Sender<()>,
    ) -> Result<PipeResponse, String> {
        send_message_inner(project_path, msg_type, message, None, Some(acceptance_tx)).await
    }

    pub async fn send_message(
        project_path: &str,
        msg_type: &str,
        message: &str,
    ) -> Result<PipeResponse, String> {
        send_message_with_timeout(project_path, msg_type, message, Duration::from_secs(35)).await
    }

    pub async fn disconnect_with_reason(project_path: &str, reason: &str) {
        let native_pipe_name = get_native_pipe_name(project_path);
        let project_key = project_connection_key(project_path);

        let conns = {
            let mut map = connections().lock().await;
            map.remove(&native_pipe_name)
                .into_iter()
                .collect::<Vec<_>>()
        };

        active_connections().lock().await.remove(&project_key);

        for conn in conns {
            close_connection(&conn, reason.to_string()).await;
        }
    }

    pub async fn disconnect(project_path: &str) {
        disconnect_with_reason(project_path, "disconnected for recompile").await;
    }

    #[cfg(all(test, windows))]
    mod tests {
        use super::*;
        use tokio::net::windows::named_pipe::ServerOptions;

        #[tokio::test]
        async fn concurrent_first_connect_is_single_flight() {
            let unique = format!(
                "{}_{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock")
                    .as_nanos()
            );
            let pipe_name = format!(r"\\.\pipe\locus_transport_singleflight_{unique}");
            let project_key = format!("singleflight-project-{unique}");
            let server = ServerOptions::new()
                .first_pipe_instance(true)
                .create(&pipe_name)
                .expect("create test pipe");
            let server_task = tokio::spawn(async move {
                server.connect().await.expect("accept test pipe client");
                tokio::time::sleep(Duration::from_secs(2)).await;
            });

            let (first, second) = tokio::join!(
                connect_pipe(project_key.clone(), pipe_name.clone(), 1),
                connect_pipe(project_key, pipe_name.clone(), 1),
            );
            let first = first.expect("first connection");
            let second = second.expect("second connection should reuse the first");
            assert!(Arc::ptr_eq(&first, &second));

            remove_connection_if_same(&pipe_name, &first).await;
            close_connection(&first, "test complete".to_string()).await;
            server_task.abort();
        }

        #[test]
        fn parses_broker_acceptance_request_id() {
            let env = PipeEnvelope {
                id: None,
                reply_to: None,
                kind: BROKER_REQUEST_ACCEPTED_EVENT.to_string(),
                ok: Some(true),
                message: Some(r#"{"requestId":"req-42","requestType":"execute_code"}"#.to_string()),
                error: None,
                process_id: None,
                process_path: None,
            };

            assert_eq!(broker_accepted_request_id(&env).as_deref(), Some("req-42"));
        }

        #[tokio::test]
        async fn broker_acks_are_quiet_for_known_requests_and_diagnose_untracked_frames() {
            use tracing::instrument::WithSubscriber;

            #[derive(Clone, Default)]
            struct LogWriter(Arc<std::sync::Mutex<Vec<u8>>>);

            impl std::io::Write for LogWriter {
                fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                    self.0.lock().unwrap().extend_from_slice(bytes);
                    Ok(bytes.len())
                }

                fn flush(&mut self) -> std::io::Result<()> {
                    Ok(())
                }
            }

            tokio::time::timeout(Duration::from_secs(5), async {
                let pipe_name = format!(r"\\.\pipe\locus_transport_acks_{}", uuid::Uuid::new_v4());
                let mut server = ServerOptions::new()
                    .first_pipe_instance(true)
                    .create(&pipe_name)
                    .expect("create test pipe");
                let client = ClientOptions::new()
                    .open(&pipe_name)
                    .expect("open test pipe");
                server.connect().await.expect("accept test client");
                let (reader, writer) = tokio::io::split(client);
                let conn = Arc::new(UnityPipeConnection {
                    project_key: pipe_name.clone(),
                    pipe_name,
                    writer: Mutex::new(Some(writer)),
                    pending: Mutex::new(PendingRequests::default()),
                    reader_abort: Mutex::new(None),
                });

                let mut responses = Vec::new();
                for id in ["poll", "execute", "fast", "cancelled", "barrier"] {
                    let (tx, rx) = oneshot::channel();
                    let (acceptance, accepted) = oneshot::channel();
                    let subscription = (id != "poll").then_some(acceptance);
                    conn.pending
                        .lock()
                        .await
                        .insert(id.to_string(), tx, subscription);
                    responses.push((id, rx, accepted));
                }
                drop(PendingRequestGuard::new(
                    conn.clone(),
                    "cancelled".to_string(),
                ));
                // Waiting for the callback to close observes asynchronous guard
                // cleanup without sleeps or assuming a particular task schedule.
                let (_, cancelled, cancelled_acceptance) = responses.remove(3);
                assert!(cancelled_acceptance.await.is_err());
                assert!(cancelled.await.is_err());

                let logs = LogWriter::default();
                let capture = logs.clone();
                let subscriber = tracing_subscriber::fmt()
                    .without_time()
                    .with_ansi(false)
                    .with_max_level(tracing::Level::TRACE)
                    .with_writer(move || capture.clone())
                    .finish();
                let reader_task =
                    tokio::spawn(reader_loop(conn.clone(), reader).with_subscriber(subscriber));
                *conn.reader_abort.lock().await = Some(reader_task.abort_handle());

                let ack = |id: &str| {
                    serde_json::json!({
                        "type": BROKER_REQUEST_ACCEPTED_EVENT,
                        "message": serde_json::json!({ "requestId": id }).to_string(),
                    })
                };
                let response = |id: &str| {
                    serde_json::json!({
                        "reply_to": id, "type": "response", "ok": true, "message": id,
                    })
                };
                let frames = [
                    ack("poll"),
                    ack("poll"),
                    ack("execute"),
                    ack("execute"),
                    response("poll"),
                    response("fast"),
                    ack("fast"),
                    ack("cancelled"),
                    response("execute"),
                    ack("execute"),
                    ack("never-sent"),
                    serde_json::json!({ "type": BROKER_REQUEST_ACCEPTED_EVENT, "message": "{}" }),
                    response("barrier"),
                ];
                for frame in frames {
                    let mut bytes = serde_json::to_vec(&frame).unwrap();
                    bytes.push(b'\n');
                    server.write_all(&bytes).await.expect("write broker frame");
                }
                server.flush().await.expect("flush broker frames");

                for (id, rx, accepted) in responses {
                    let response = rx.await.expect("response channel").expect("response");
                    assert_eq!(response.message.as_deref(), Some(id));
                    if id == "execute" {
                        accepted.await.expect("subscribed ACK delivered");
                    } else {
                        assert!(accepted.await.is_err(), "no synthetic ACK for {id}");
                    }
                }
                // The barrier response ensures all preceding ACKs were handled.
                let output = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
                assert_eq!(
                    output.matches("received broker acceptance").count(),
                    1,
                    "{output}"
                );
                assert!(
                    output.contains("untracked request id: never-sent"),
                    "{output}"
                );
                assert!(
                    output.contains("malformed broker request acceptance"),
                    "{output}"
                );
                close_connection(&conn, "test complete".to_string()).await;
            })
            .await
            .expect("broker ACK test timed out");
        }

        #[tokio::test]
        async fn out_of_order_responses_are_dispatched_by_reply_to() {
            let unique = format!(
                "{}_{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock")
                    .as_nanos()
            );
            let pipe_name = format!(r"\\.\pipe\locus_transport_reply_order_{unique}");
            let project_key = format!("reply-order-project-{unique}");
            let mut server = ServerOptions::new()
                .first_pipe_instance(true)
                .create(&pipe_name)
                .expect("create test pipe");
            let connect_task = tokio::spawn(connect_pipe(project_key, pipe_name.clone(), 1));
            server.connect().await.expect("accept test pipe client");
            let conn = connect_task
                .await
                .expect("connect task")
                .expect("connect client");

            let (first_tx, first_rx) = oneshot::channel();
            let (second_tx, second_rx) = oneshot::channel();
            {
                let mut pending = conn.pending.lock().await;
                pending.insert("req-first".to_string(), first_tx, None);
                pending.insert("req-second".to_string(), second_tx, None);
            }

            server
                .write_all(
                    b"{\"reply_to\":\"req-second\",\"type\":\"response\",\"ok\":true,\"message\":\"second\"}\n\
{\"reply_to\":\"req-first\",\"type\":\"response\",\"ok\":true,\"message\":\"first\"}\n",
                )
                .await
                .expect("write reversed responses");
            server.flush().await.expect("flush reversed responses");

            let first = first_rx
                .await
                .expect("first response channel")
                .expect("first response");
            let second = second_rx
                .await
                .expect("second response channel")
                .expect("second response");
            assert_eq!(first.message.as_deref(), Some("first"));
            assert_eq!(second.message.as_deref(), Some("second"));

            remove_connection_if_same(&pipe_name, &conn).await;
            close_connection(&conn, "test complete".to_string()).await;
        }

        /// A broker that answers capability and request-state queries itself,
        /// reporting `running` as in flight and every other id as finished,
        /// and never replies to anything else.
        async fn reply_state_broker(
            server: tokio::net::windows::named_pipe::NamedPipeServer,
            capabilities: &'static str,
        ) {
            use tokio::io::AsyncBufReadExt;
            let (read, mut write) = tokio::io::split(server);
            let mut lines = BufReader::new(read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let request: serde_json::Value =
                    serde_json::from_str(&line).expect("request frame");
                let message = match request["type"].as_str() {
                    Some("bridge_capabilities") => capabilities.to_string(),
                    Some("request_state") => {
                        let ids: Vec<String> =
                            serde_json::from_str(request["message"].as_str().unwrap()).unwrap();
                        let states = ids
                            .into_iter()
                            .map(|id| {
                                let state = if id == "running" { "inflight" } else { "none" };
                                (id, serde_json::Value::from(state))
                            })
                            .collect::<serde_json::Map<_, _>>();
                        serde_json::Value::Object(states).to_string()
                    }
                    _ => continue,
                };
                let mut frame = serde_json::to_vec(&serde_json::json!({
                    "reply_to": request["id"], "type": "response", "ok": true, "message": message,
                }))
                .unwrap();
                frame.push(b'\n');
                if write.write_all(&frame).await.is_err() {
                    return;
                }
            }
        }

        async fn connect_to_reply_state_broker(
            name: &str,
            capabilities: &'static str,
        ) -> (
            String,
            Arc<UnityPipeConnection>,
            tokio::task::JoinHandle<()>,
        ) {
            let pipe_name = format!(r"\\.\pipe\locus_transport_{name}_{}", uuid::Uuid::new_v4());
            let server = ServerOptions::new()
                .first_pipe_instance(true)
                .create(&pipe_name)
                .expect("create test pipe");
            let connect_task = tokio::spawn(connect_pipe(
                format!("{name}-project"),
                pipe_name.clone(),
                1,
            ));
            server.connect().await.expect("accept test pipe client");
            let broker = tokio::spawn(reply_state_broker(server, capabilities));
            let conn = connect_task
                .await
                .expect("connect task")
                .expect("connect client");
            (pipe_name, conn, broker)
        }

        #[tokio::test]
        async fn a_reply_the_broker_finished_but_never_delivered_fails_the_request() {
            let (pipe_name, conn, broker) =
                connect_to_reply_state_broker("lost_reply", "broker_v1,broker_request_state_v1")
                    .await;
            let (lost_tx, lost_rx) = oneshot::channel();
            let (running_tx, mut running_rx) = oneshot::channel();
            {
                let mut pending = conn.pending.lock().await;
                pending.insert("lost".to_string(), lost_tx, None);
                pending.insert("running".to_string(), running_tx, None);
            }

            let error = tokio::time::timeout(Duration::from_secs(5), lost_rx)
                .await
                .expect("the watchdog fails a lost reply")
                .expect("response channel")
                .expect_err("lost reply is an error");
            assert!(error.starts_with("Unity response lost"), "{error}");
            // A request the broker still runs keeps waiting.
            assert!(matches!(
                running_rx.try_recv(),
                Err(oneshot::error::TryRecvError::Empty)
            ));

            remove_connection_if_same(&pipe_name, &conn).await;
            close_connection(&conn, "test complete".to_string()).await;
            broker.abort();
        }

        #[tokio::test]
        async fn brokers_without_request_state_are_not_checked() {
            let (pipe_name, conn, broker) =
                connect_to_reply_state_broker("no_request_state", "broker_v1").await;
            let (tx, mut rx) = oneshot::channel();
            conn.pending
                .lock()
                .await
                .insert("lost".to_string(), tx, None);
            tokio::time::sleep(REPLY_WATCH_MIN_AGE + 6 * REPLY_WATCH_INTERVAL).await;
            assert!(matches!(
                rx.try_recv(),
                Err(oneshot::error::TryRecvError::Empty)
            ));

            remove_connection_if_same(&pipe_name, &conn).await;
            close_connection(&conn, "test complete".to_string()).await;
            broker.abort();
        }

        #[test]
        fn service_scope_is_removed_at_the_service_generation_boundary() {
            use crate::workspace_service::event::WorkspaceEventScope;
            use crate::workspace_service::identity::{CheckoutId, ProjectId, ServiceInstanceId};

            let project_path = format!("transport-scope-{}", uuid::Uuid::new_v4());
            let project_key = project_connection_key(&project_path);
            let scope = WorkspaceEventScope {
                project_id: ProjectId::new("project-test").expect("project id"),
                checkout_id: CheckoutId::new("checkout-test").expect("checkout id"),
                workspace_generation: 7,
                materialization_epoch: None,
                service_instance_id: Some(
                    ServiceInstanceId::new("unity-test").expect("service instance id"),
                ),
                service_generation: Some(11),
            };

            set_service_event_scope(&project_path, Some(scope.clone()));
            assert_eq!(
                service_event_scope(&project_key).and_then(|current| current.service_generation),
                Some(11)
            );
            set_service_event_scope(&project_path, None);
            assert!(service_event_scope(&project_key).is_none());
        }
    }
}

// ── Public dispatch ──────────────────────────────────────────────────

#[cfg(any(windows, target_os = "macos"))]
pub fn set_event_app_handle(app_handle: tauri::AppHandle) {
    client::set_event_app_handle(app_handle);
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn set_event_app_handle(_app_handle: tauri::AppHandle) {}

#[cfg(any(windows, target_os = "macos"))]
pub fn set_service_event_scope(
    project_path: &str,
    scope: Option<crate::workspace_service::event::WorkspaceEventScope>,
) {
    client::set_service_event_scope(project_path, scope);
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn set_service_event_scope(
    _project_path: &str,
    _scope: Option<crate::workspace_service::event::WorkspaceEventScope>,
) {
}

#[cfg(any(windows, target_os = "macos"))]
pub fn emit_project_event<T: serde::Serialize + Clone>(
    project_path: &str,
    event_name: &str,
    payload: T,
) -> bool {
    client::emit_project_event(project_path, event_name, payload)
}

#[cfg(any(windows, target_os = "macos"))]
pub fn emit_app_event<T: serde::Serialize + Clone>(event_name: &str, payload: T) -> bool {
    client::emit_app_event(event_name, payload)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn emit_app_event<T: serde::Serialize + Clone>(_event_name: &str, _payload: T) -> bool {
    false
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn emit_project_event<T: serde::Serialize + Clone>(
    _project_path: &str,
    _event_name: &str,
    _payload: T,
) -> bool {
    false
}

#[cfg(any(windows, target_os = "macos"))]
pub async fn send_message(
    project_path: &str,
    msg_type: &str,
    message: &str,
) -> Result<PipeResponse, String> {
    client::send_message(project_path, msg_type, message).await
}

#[cfg(any(windows, target_os = "macos"))]
pub async fn send_message_with_timeout(
    project_path: &str,
    msg_type: &str,
    message: &str,
    timeout: Duration,
) -> Result<PipeResponse, String> {
    client::send_message_with_timeout(project_path, msg_type, message, timeout).await
}

#[cfg(any(windows, target_os = "macos"))]
pub async fn send_message_without_timeout(
    project_path: &str,
    msg_type: &str,
    message: &str,
) -> Result<PipeResponse, String> {
    client::send_message_without_timeout(project_path, msg_type, message).await
}

#[cfg(any(windows, target_os = "macos"))]
pub async fn send_message_without_timeout_with_acceptance(
    project_path: &str,
    msg_type: &str,
    message: &str,
    acceptance_tx: tokio::sync::oneshot::Sender<()>,
) -> Result<PipeResponse, String> {
    client::send_message_without_timeout_with_acceptance(
        project_path,
        msg_type,
        message,
        acceptance_tx,
    )
    .await
}

#[cfg(any(windows, target_os = "macos"))]
pub async fn send_message_if_writer_free(
    project_path: &str,
    msg_type: &str,
    message: &str,
    response_timeout: Duration,
) -> Result<Option<PipeResponse>, String> {
    client::send_message_if_writer_free(project_path, msg_type, message, response_timeout)
        .await
}

#[cfg(not(any(windows, target_os = "macos")))]
pub async fn send_message_if_writer_free(
    _project_path: &str,
    _msg_type: &str,
    _message: &str,
    _response_timeout: Duration,
) -> Result<Option<PipeResponse>, String> {
    Err("Unity bridge requires Windows or macOS".to_string())
}

#[cfg(not(any(windows, target_os = "macos")))]
pub async fn send_message(
    _project_path: &str,
    _msg_type: &str,
    _message: &str,
) -> Result<PipeResponse, String> {
    Err("Unity bridge requires Windows or macOS".to_string())
}

#[cfg(not(any(windows, target_os = "macos")))]
pub async fn send_message_with_timeout(
    _project_path: &str,
    _msg_type: &str,
    _message: &str,
    _timeout: Duration,
) -> Result<PipeResponse, String> {
    Err("Unity bridge requires Windows or macOS".to_string())
}

#[cfg(not(any(windows, target_os = "macos")))]
pub async fn send_message_without_timeout(
    _project_path: &str,
    _msg_type: &str,
    _message: &str,
) -> Result<PipeResponse, String> {
    Err("Unity bridge requires Windows or macOS".to_string())
}

#[cfg(not(any(windows, target_os = "macos")))]
pub async fn send_message_without_timeout_with_acceptance(
    _project_path: &str,
    _msg_type: &str,
    _message: &str,
    _acceptance_tx: tokio::sync::oneshot::Sender<()>,
) -> Result<PipeResponse, String> {
    Err("Unity bridge requires Windows or macOS".to_string())
}

#[cfg(any(windows, target_os = "macos"))]
pub async fn disconnect(project_path: &str) {
    client::disconnect(project_path).await;
}

#[cfg(any(windows, target_os = "macos"))]
pub async fn disconnect_with_reason(project_path: &str, reason: &str) {
    client::disconnect_with_reason(project_path, reason).await;
}

#[cfg(not(any(windows, target_os = "macos")))]
pub async fn disconnect(_project_path: &str) {}

#[cfg(not(any(windows, target_os = "macos")))]
pub async fn disconnect_with_reason(_project_path: &str, _reason: &str) {}
