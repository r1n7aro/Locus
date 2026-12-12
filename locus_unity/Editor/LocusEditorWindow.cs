using UnityEngine;
using UnityEditor;

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.IO.Pipes;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading.Tasks;
#if UNITY_EDITOR_WIN
using Microsoft.Win32;
#endif

namespace Locus
{
    public sealed class LocusFileAttachment
    {
        public string Path { get; }
        public string Name { get; }
        public string TypeLabel { get; }
        public string Source { get; }

        public LocusFileAttachment(
            string path,
            string name = "",
            string typeLabel = "",
            string source = "")
        {
            Path = path ?? "";
            Name = name ?? "";
            TypeLabel = typeLabel ?? "";
            Source = source ?? "";
        }
    }

    public sealed class LocusEditorWindow : EditorWindow
    {
        private const bool OverlaySyncEnabled = true;
        private const string SendToLocusEvent = "unity-send-to-locus";
        private const string PipeNamePrefix = "locus_tauri_unity_embed_";
        private const string FullPipeNamePrefix = @"\\.\pipe\";
        private const double SyncIntervalSeconds = 0.12d;
        private const double InactiveSyncIntervalSeconds = 0.5d;
        private const double ResizeSyncIntervalSeconds = 1d / 60d;
        private const double ResizeBoostDurationSeconds = 0.35d;
        private const double AssetDragStateRefreshSeconds = 0.35d;
        private const double HeartbeatIntervalSeconds = 2d;
        private const double DesktopProbeIntervalSeconds = 2d;
        private const double EmbedFeatureProbeIntervalSeconds = 1d;
        private const double HostWindowProbeIntervalSeconds = 2d;
        private const string EmbedDisabledMarkerName = "UnityEmbed.disabled";
        private const string CloseReasonWindowClosed = "windowClosed";
        private const string CloseReasonWindowDisabled = "windowDisabled";
        private const string CloseReasonEditorQuit = "editorQuit";
        private const string CloseReasonDomainReload = "domainReload";
        private const string CloseReasonFeatureDisabled = "featureDisabled";
        private const string DefaultWindowId = "session";
        private const string DefaultTargetKind = "session";
        private const string TargetKindSession = "session";
        private const string TargetKindView = "view";

        private static Texture2D _titleIcon;
        private static bool _lifecycleHooksRegistered;
        private static bool _assemblyReloadInProgress;
        private static bool _editorQuitting;
        private static bool _creatingFrontendWindow;
        private static volatile bool _globalAssetDragStateSendInFlight;
        private static double _nextGlobalAssetDragStateAt;
        private static string _lastGlobalAssetDragSignature = "";
        private static readonly DroppedAssetRef[] EmptyDroppedAssetRefs = new DroppedAssetRef[0];
        private static readonly DroppedAssetRefKeyComparer DroppedAssetRefKeys =
            new DroppedAssetRefKeyComparer();
        private static readonly List<DroppedAssetRef> DroppedAssetRefsScratch =
            new List<DroppedAssetRef>(16);
        private static readonly HashSet<DroppedAssetRefKey> DroppedAssetRefsSeenScratch =
            new HashSet<DroppedAssetRefKey>(DroppedAssetRefKeys);
        private static readonly List<DroppedAssetRef> SelectedAssetRefsScratch =
            new List<DroppedAssetRef>(16);
        private static readonly HashSet<DroppedAssetRefKey> SelectedAssetRefsSeenScratch =
            new HashSet<DroppedAssetRefKey>(DroppedAssetRefKeys);
        private static readonly List<DroppedAssetRef> SanitizedAssetRefsScratch =
            new List<DroppedAssetRef>(16);
        private static readonly HashSet<DroppedAssetRefKey> SanitizedAssetRefsSeenScratch =
            new HashSet<DroppedAssetRefKey>(DroppedAssetRefKeys);
        private double _nextSyncAt;
        private double _resizeBoostUntil;
        private volatile bool _sendInFlight;
        private volatile bool _sentOpen;
        private bool _closing;
        private bool _nativeParked;
        private volatile int _failedSends;
        private string _statusMessage = "正在连接 Locus…";
        private string _webViewState = "loading", _webViewError;
        private bool _showConnectionDetails;
        private double _nextStatusAt;
        private volatile bool _statusInFlight;
        private string _pendingStatus;
        [Serializable] private sealed class WebViewStatus { public string state, error; }
        private bool _hasScreenRect;
        private float _pixelsPerPoint = 1;
        private int _screenX;
        private int _screenY;
        private int _screenWidth;
        private int _screenHeight;
        private double _nextHeartbeatAt;
        private double _nextAssetDragStateAt;
        private string _lastAssetDragSignature = "";
        private bool _hasLastSent;
        private int _lastSentX;
        private int _lastSentY;
        private int _lastSentWidth;
        private int _lastSentHeight;
        private bool _lastSentVisible;
        private long _lastSentParentHwnd;
        private long _controlRevision;
        private double _nextDesktopProbeAt;
        private double _nextEmbedFeatureProbeAt;
        private double _nextHostWindowProbeAt;
        private bool _embedFeatureInitialized;
        private bool _embedFeatureEnabled = true;
        private volatile LocusDesktopInstall _desktopInstall = LocusDesktopInstall.NotFound;
        private volatile bool _desktopProcessRunning;
        private volatile bool _desktopProbeInFlight;
        private volatile bool _desktopLaunchInFlight;
        private volatile bool _assetDragStateSendInFlight;
        [SerializeField] private string _windowId = DefaultWindowId;
        [SerializeField] private string _targetKind = DefaultTargetKind;
        [SerializeField] private string _targetId = "";
        [SerializeField] private string _windowTitle = "Locus";
        [SerializeField] private bool _frontendWindowConfigured = true;
        private string _instanceId = "";

        [Serializable]
        private sealed class EmbedControlMessage
        {
            public string type;
            public string windowId;
            public string targetKind;
            public string targetId;
            public string title;
            public string instanceId;
            public long revision;
            public int x;
            public int y;
            public int width;
            public int height;
            public bool visible;
            public long parentHwnd;
            public string reason;
            public DroppedAssetRef[] assetRefs;
            // Set to "reloading" while the managed domain reloads so the Tauri
            // server retains the overlay (the native client keeps the pipe up).
            public string managedOverlayState;
        }

        [Serializable]
        private sealed class SendToLocusMessage
        {
            public DroppedAssetRef[] assetRefs;
            public LocusFileDropRef[] files;
        }

        [Serializable]
        internal sealed class OpenFrontendWindowRequest
        {
            public string windowId;
            public string targetKind;
            public string targetId;
            public string title;
            public string windowLabel;
            public string hostUrl;
        }

        [Serializable]
        internal sealed class DroppedAssetRef
        {
            public string path;
            public string kind;
            public string name;
            public string typeLabel;
            public string source;
        }

        [Serializable]
        private sealed class LocusFileDropRef
        {
            public string path;
            public string name;
            public string typeLabel;
            public bool isDir;
            public string source;
        }

        private struct DroppedAssetRefKey
        {
            public readonly string Kind;
            public readonly string Path;

            public DroppedAssetRefKey(string kind, string path)
            {
                Kind = kind ?? "";
                Path = path ?? "";
            }
        }

        private sealed class DroppedAssetRefKeyComparer : IEqualityComparer<DroppedAssetRefKey>
        {
            public bool Equals(DroppedAssetRefKey left, DroppedAssetRefKey right)
            {
                return string.Equals(left.Kind, right.Kind, StringComparison.Ordinal)
                    && string.Equals(left.Path, right.Path, StringComparison.OrdinalIgnoreCase);
            }

            public int GetHashCode(DroppedAssetRefKey key)
            {
                unchecked
                {
                    int kindHash = StringComparer.Ordinal.GetHashCode(key.Kind ?? "");
                    int pathHash = StringComparer.OrdinalIgnoreCase.GetHashCode(key.Path ?? "");
                    return (kindHash * 397) ^ pathHash;
                }
            }
        }

        private sealed class LocusDesktopInstall
        {
            public static readonly LocusDesktopInstall NotFound = new LocusDesktopInstall(false, "");

            public readonly bool IsInstalled;
            public readonly string ExecutablePath;

            public LocusDesktopInstall(bool isInstalled, string executablePath)
            {
                IsInstalled = isInstalled;
                ExecutablePath = executablePath ?? "";
            }
        }

        [MenuItem("Window/Locus")]
        public static void OpenWindow()
        {
#if UNITY_EDITOR_OSX
            // WebView2 embedding is Windows-only. LaunchServices also
            // activates an existing standalone Locus instance.
            Process.Start(new ProcessStartInfo("/usr/bin/open", "-b com.locus.app")
            {
                UseShellExecute = false
            })?.Dispose();
#else
            LocusEditorWindow window = GetWindow<LocusEditorWindow>();
            window.ConfigureFrontendWindow(DefaultWindowId, TargetKindSession, "", "Locus");
            window.minSize = new Vector2(360f, 420f);
            window.Show();
            if (OverlaySyncEnabled)
                window.SendOpenOrUpdate(true);
#endif
        }

        internal static string OpenFrontendWindowFromJson(string json)
        {
            if (!LocusWebViewNative.Supported)
                throw new NotSupportedException("Use the standalone Locus app on this platform.");
            OpenFrontendWindowRequest request = ParseOpenFrontendWindowRequest(json);
            LocusEditorWindow window = OpenFrontendWindow(
                request.windowId,
                request.targetKind,
                request.targetId,
                request.title);
            return window != null ? "ok" : "failed";
        }

        internal static LocusEditorWindow OpenFrontendWindow(
            string windowId,
            string targetKind,
            string targetId,
            string title)
        {
            EnsureLifecycleHooks();
            string normalizedWindowId = NormalizeWindowId(windowId);
            string normalizedTargetKind = NormalizeTargetKind(targetKind);
            string normalizedTargetId = (targetId ?? "").Trim();
            string normalizedTitle = NormalizeWindowTitle(title, normalizedTargetKind, normalizedTargetId);

            LocusEditorWindow window = FindFrontendWindow(normalizedWindowId);
            bool reused = window != null;
            if (!reused)
            {
                _creatingFrontendWindow = true;
                try
                {
                    window = CreateInstance<LocusEditorWindow>();
                }
                finally
                {
                    _creatingFrontendWindow = false;
                }
            }

            window.ConfigureFrontendWindow(
                normalizedWindowId,
                normalizedTargetKind,
                normalizedTargetId,
                normalizedTitle);
            window.minSize = new Vector2(360f, 420f);
            window.Show();
            window.Focus();
            if (OverlaySyncEnabled)
                window.SendOpenOrUpdate(true);
            return window;
        }

        internal static bool QueueOutboundAssetDrag(
            DroppedAssetRef[] assetRefs,
            out string message)
        {
            DroppedAssetRef[] sanitized = SanitizeOutboundAssetDragRefs(assetRefs);
            if (sanitized.Length == 0)
            {
                message = "No supported Unity references were provided.";
                return false;
            }

            bool queued = LocusExternalAssetDragBridge.QueueAssetDrag(sanitized, out message);
            if (queued)
            {
                foreach (LocusEditorWindow window in Resources.FindObjectsOfTypeAll<LocusEditorWindow>())
                {
                    if (window == null)
                        continue;
                    window._statusMessage = "Unity drag reference armed.";
                    window.Repaint();
                }
            }
            return queued;
        }

        internal static void CancelOutboundAssetDrag()
        {
            LocusExternalAssetDragBridge.CancelAssetDrag();
            foreach (LocusEditorWindow window in Resources.FindObjectsOfTypeAll<LocusEditorWindow>())
            {
                if (window == null)
                    continue;
                window._statusMessage = "Unity drag reference cleared.";
                window.Repaint();
            }
        }

        [MenuItem("Assets/Send to Locus", false, 0)]
        private static void SendSelectedAssetsToLocusMenu()
        {
            SendSelectedRefsToLocus();
        }

        [MenuItem("Assets/Send to Locus", true)]
        private static bool ValidateSendSelectedAssetsToLocusMenu()
        {
            return BuildSelectedAssetRefs().Length > 0;
        }

        [MenuItem("GameObject/Send to Locus", false, 0)]
        private static void SendSelectedGameObjectsToLocusMenu()
        {
            SendSelectedRefsToLocus();
        }

        [MenuItem("GameObject/Send to Locus", true)]
        private static bool ValidateSendSelectedGameObjectsToLocusMenu()
        {
            return BuildSelectedAssetRefs().Length > 0;
        }

        private static void SendSelectedRefsToLocus()
        {
            SendToLocus();
        }

        /// <summary>
        /// Sends the current Unity selection to the most recently focused Locus composer.
        /// </summary>
        public static bool SendToLocus()
        {
            DroppedAssetRef[] assetRefs = BuildSelectedAssetRefs();
            if (assetRefs.Length == 0)
                return false;

            return SendToLocus(new SendToLocusMessage
            {
                assetRefs = assetRefs
            });
        }

        /// <summary>
        /// Sends explicit local files or folders to the most recently focused Locus composer.
        /// Invalid or missing paths are ignored; returns false when no attachment can be sent.
        /// </summary>
        public static bool SendToLocus(IReadOnlyList<LocusFileAttachment> attachments)
        {
            if (attachments == null)
                throw new ArgumentNullException(nameof(attachments));

            LocusFileDropRef[] files = BuildLocalFileDropRefs(attachments);
            if (files.Length == 0)
                return false;

            return SendToLocus(new SendToLocusMessage
            {
                files = files
            });
        }

        private static bool SendToLocus(SendToLocusMessage message)
        {
            return LocusBridge.TrySendEventToRust(
                SendToLocusEvent,
                JsonUtility.ToJson(message));
        }

        private static void EnsureLifecycleHooks()
        {
            if (_lifecycleHooksRegistered)
                return;

            _lifecycleHooksRegistered = true;
            AssemblyReloadEvents.beforeAssemblyReload += OnBeforeAssemblyReload;
            AssemblyReloadEvents.afterAssemblyReload += OnAfterAssemblyReload;
            EditorApplication.quitting += OnEditorQuitting;
        }

        private static OpenFrontendWindowRequest ParseOpenFrontendWindowRequest(string json)
        {
            string payload = (json ?? "").Trim();
            if (payload.StartsWith("{", StringComparison.Ordinal))
            {
                try
                {
                    OpenFrontendWindowRequest request =
                        JsonUtility.FromJson<OpenFrontendWindowRequest>(payload);
                    if (request != null)
                        return request;
                }
                catch (Exception ex)
                {
                    UnityEngine.Debug.LogWarning("[Locus] Failed to parse open_frontend_window payload: " + ex.Message);
                }
            }
            return new OpenFrontendWindowRequest();
        }

        private static LocusEditorWindow FindFrontendWindow(string windowId)
        {
            foreach (LocusEditorWindow window in Resources.FindObjectsOfTypeAll<LocusEditorWindow>())
            {
                if (window == null)
                    continue;
                window.EnsureWindowIdentity();
                if (string.Equals(window._windowId, windowId, StringComparison.Ordinal))
                    return window;
            }
            return null;
        }

        private static string NormalizeWindowId(string windowId)
        {
            string value = (windowId ?? "").Trim();
            return string.IsNullOrEmpty(value) ? DefaultWindowId : value;
        }

        private static string NormalizeTargetKind(string targetKind)
        {
            return string.Equals((targetKind ?? "").Trim(), TargetKindView, StringComparison.Ordinal)
                ? TargetKindView
                : TargetKindSession;
        }

        private static string NormalizeWindowTitle(
            string title,
            string targetKind,
            string targetId)
        {
            string value = (title ?? "").Trim();
            if (!string.IsNullOrEmpty(value))
                return value;

            if (string.Equals(targetKind, TargetKindView, StringComparison.Ordinal))
                return string.IsNullOrEmpty(targetId) ? "View" : targetId;

            return string.IsNullOrEmpty(targetId) ? "Locus" : "Locus Session (" + targetId + ")";
        }

        private void ConfigureFrontendWindow(
            string windowId,
            string targetKind,
            string targetId,
            string title)
        {
            _windowId = NormalizeWindowId(windowId);
            _targetKind = NormalizeTargetKind(targetKind);
            _targetId = (targetId ?? "").Trim();
            _windowTitle = NormalizeWindowTitle(title, _targetKind, _targetId);
            _frontendWindowConfigured = true;
            EnsureInstanceId();
            titleContent = CreateTitleContent(_windowTitle);
        }

        private void EnsureWindowIdentity()
        {
            _windowId = NormalizeWindowId(_windowId);
            _targetKind = NormalizeTargetKind(_targetKind);
            _targetId = (_targetId ?? "").Trim();
            _windowTitle = NormalizeWindowTitle(_windowTitle, _targetKind, _targetId);
            EnsureInstanceId();
            titleContent = CreateTitleContent(_windowTitle);
        }

        private void EnsureInstanceId()
        {
            if (string.IsNullOrEmpty(_instanceId))
                _instanceId = Guid.NewGuid().ToString("N");
        }

        private void BeginControlEpoch()
        {
            _closing = false;
            _nativeParked = false;
            _instanceId = Guid.NewGuid().ToString("N");
            _controlRevision = 0;
            _sentOpen = false;
            _hasLastSent = false;
            _nextHeartbeatAt = 0d;
        }

        private bool RefreshEmbedFeatureState(bool force)
        {
            double now = EditorApplication.timeSinceStartup;
            if (!force && _embedFeatureInitialized && now < _nextEmbedFeatureProbeAt)
                return _embedFeatureEnabled;

            _nextEmbedFeatureProbeAt = now + EmbedFeatureProbeIntervalSeconds;
            bool enabled = LocusWebViewNative.Supported && !File.Exists(GetEmbedDisabledMarkerPath());
            if (!_embedFeatureInitialized)
            {
                _embedFeatureInitialized = true;
                _embedFeatureEnabled = enabled;
                return enabled;
            }
            if (_embedFeatureEnabled == enabled)
                return enabled;

            if (!enabled && _sentOpen && _frontendWindowConfigured)
                SendClose(CloseReasonFeatureDisabled);

            _embedFeatureEnabled = enabled;
            if (enabled)
            {
                BeginControlEpoch();
                _nextSyncAt = 0d;
            }
            return enabled;
        }

        private static string GetEmbedDisabledMarkerPath()
        {
            try
            {
                DirectoryInfo projectRoot = Directory.GetParent(Application.dataPath);
                if (projectRoot == null)
                    return "";
                return Path.Combine(
                    projectRoot.FullName,
                    "Library",
                    "Locus",
                    EmbedDisabledMarkerName);
            }
            catch
            {
                return "";
            }
        }

        private static void OnBeforeAssemblyReload()
        {
            _assemblyReloadInProgress = true;
        }

        private static void OnAfterAssemblyReload()
        {
            _assemblyReloadInProgress = false;
        }

        private static void OnEditorQuitting()
        {
            _editorQuitting = true;
        }

        private void OnEnable()
        {
            EnsureLifecycleHooks();
            if (_creatingFrontendWindow)
                _frontendWindowConfigured = false;
            else if (!_frontendWindowConfigured)
                _frontendWindowConfigured = true;
            EnsureWindowIdentity();
            BeginControlEpoch();
            minSize = new Vector2(360f, 420f);
            RefreshDesktopState(false);
            RefreshEmbedFeatureState(true);
            if (OverlaySyncEnabled)
            {
                EditorApplication.update += SyncOverlay;
                if (_frontendWindowConfigured && _embedFeatureEnabled)
                    SendOpenOrUpdate(true);
            }
        }

        private void OnDisable()
        {
            if (OverlaySyncEnabled)
            {
                EditorApplication.update -= SyncOverlay;
                if (_frontendWindowConfigured && _embedFeatureEnabled)
                {
                    // During a domain reload the native overlay client keeps the
                    // connection alive, so signal "reloading" (the Tauri server
                    // retains the overlay) instead of closing it and flickering.
                    if (_assemblyReloadInProgress && LocusBridge.IsNativeBridgeActive)
                        SendOverlayReloading();
                    else
                        SendClose(GetDisableCloseReason());
                }
            }
            DisconnectPipe();
        }

        private void SendOverlayReloading()
        {
            try
            {
                EmbedControlMessage message = BuildMessage("update", true);
                message.managedOverlayState = "reloading";
                string json = JsonUtility.ToJson(message);
                string pipeName = GetControlPipeName();
                // Push synchronously through the native client — a Task.Run send
                // may not finish before the domain unloads.
                if (LocusBridge.NativeOverlayConnect(pipeName))
                    LocusBridge.NativeOverlayPush(json);
            }
            catch (Exception ex)
            {
                UnityEngine.Debug.LogWarning("[Locus] Overlay reloading signal failed: " + ex.Message);
            }
        }

        private void OnDestroy()
        {
            if (!OverlaySyncEnabled || !_frontendWindowConfigured || !_embedFeatureEnabled)
                return;
            if (_editorQuitting || _assemblyReloadInProgress)
                return;

            SendClose(CloseReasonWindowClosed);
        }

        private void OnFocus()
        {
            _nextHostWindowProbeAt = 0d;
            if (OverlaySyncEnabled && _embedFeatureEnabled)
                SendOpenOrUpdate(true);
        }

        private void OnGUI()
        {
            UpdateScreenRectFromGUI();
            HandleUnityObjectDrag();
            RefreshDesktopState(false);
            DrawPlaceholder();

            if (OverlaySyncEnabled && _embedFeatureEnabled && Event.current.type == EventType.Repaint)
                SendOpenOrUpdate(false);
        }

        private void SyncOverlay()
        {
            double now = EditorApplication.timeSinceStartup;
            if (!RefreshEmbedFeatureState(false))
            {
                _nextSyncAt = now + EmbedFeatureProbeIntervalSeconds;
                return;
            }
            if (now < _nextSyncAt)
                return;

            bool resizeBoostActive = IsResizeSyncBoostActive(now);
            bool inactive = _hasLastSent && !_lastSentVisible && !resizeBoostActive;
            _nextSyncAt = now + (resizeBoostActive
                ? ResizeSyncIntervalSeconds
                : inactive ? InactiveSyncIntervalSeconds : SyncIntervalSeconds);
            RefreshDesktopState(false);
            SendOpenOrUpdate(false);
            SendAssetDragState(false);
            RefreshWebViewStatus(now);

            if (_failedSends > 0 || ShouldShowStartButton() || _desktopLaunchInFlight)
                Repaint();
        }

        private void SendOpenOrUpdate(bool force)
        {
            if (_closing || !_frontendWindowConfigured || !_embedFeatureEnabled)
                return;
            if (_sendInFlight && !force)
                return;

            EmbedControlMessage message = BuildMessage(_sentOpen ? "update" : "open", true);
            if (!force && !ShouldSendMessage(message))
                return;

            _nextHeartbeatAt = EditorApplication.timeSinceStartup + HeartbeatIntervalSeconds;
            SendControlMessage(message, false);
        }

        private void RefreshWebViewStatus(double now)
        {
            string pending = System.Threading.Interlocked.Exchange(ref _pendingStatus, null);
            if (pending != null)
            {
                var status = JsonUtility.FromJson<WebViewStatus>(pending);
                bool changed = _webViewState != status.state || _webViewError != status.error;
                _webViewState = status.state;
                _webViewError = status.error;
                switch (status.state)
                {
                    case "ready": _statusMessage = ""; break;
                    case "capacity": _statusMessage = "已打开 4 个 Locus 窗口，关闭一个后自动继续。"; break;
                    case "disconnected": _statusMessage = "Locus 连接已断开"; break;
                    case "error":
                        _statusMessage = status.error == "host-recovering" ? "正在恢复 Locus…"
                            : status.error == "host-restart-required" ? "请重启 Locus 后重新连接"
                            : status.error == "load-timeout" ? "打开超时，请重试"
                            : status.error == "recovery-exhausted" ? "恢复失败，请重试"
                            : "无法显示 Locus，请重试";
                        break;
                    default: _statusMessage = "正在打开 Locus…"; break;
                }
                if (changed) Repaint();
            }
            if (_closing || _statusInFlight || now < _nextStatusAt) return;
            _nextStatusAt = now + (_webViewState == "ready" ? 3 : 1);
            string instance = _instanceId;
            string pipeName = GetControlPipeName();
            byte[] line = Encoding.UTF8.GetBytes(JsonUtility.ToJson(BuildMessage("status", false)) + "\n");
            _statusInFlight = true;
            Task.Run(async () =>
            {
                string reply;
                try
                {
                    using (var timeout = new System.Threading.CancellationTokenSource(800))
                    using (var pipe = new NamedPipeClientStream(".", pipeName, PipeDirection.InOut, PipeOptions.Asynchronous))
                    {
                        await pipe.ConnectAsync(200, timeout.Token).ConfigureAwait(false);
                        await pipe.WriteAsync(line, 0, line.Length, timeout.Token).ConfigureAwait(false);
                        byte[] buffer = new byte[8192]; int used = 0;
                        while (used < buffer.Length)
                        {
                            int count = await pipe.ReadAsync(buffer, used, buffer.Length - used, timeout.Token).ConfigureAwait(false);
                            if (count == 0) throw new IOException("Connection closed");
                            used += count;
                            if (buffer[used - 1] == 10) break;
                        }
                        if (used == buffer.Length) throw new IOException("Invalid status reply");
                        reply = Encoding.UTF8.GetString(buffer, 0, used);
                    }
                }
                catch { reply = "{\"state\":\"disconnected\"}"; }
                if (!_closing && instance == _instanceId) System.Threading.Interlocked.Exchange(ref _pendingStatus, reply);
                _statusInFlight = false;
            });
        }

        private void RetryWebView()
        {
            _statusMessage = "正在连接 Locus…";
            _webViewState = "loading";
            _webViewError = null;
            _nextStatusAt = 0;
            _nextHeartbeatAt = 0;
            SendControlMessage(BuildMessage("retry", true), true);
        }

        private void SendClose(string reason)
        {
            _closing = true;
            ParkNativeWebViewBeforeClose();
            EmbedControlMessage message = BuildMessage("close", false, reason);
            SendControlMessage(message, true);
            _sentOpen = false;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct NativeParkWindowMessage
        {
            public IntPtr hwnd;
            public uint message;
            public UIntPtr wParam;
            public IntPtr lParam;
            public uint time;
            public int x, y;
            public uint reserved;
        }
        [DllImport("user32.dll", EntryPoint = "PeekMessageW")]
        private static extern bool PeekNativeParkMessage(out NativeParkWindowMessage message, IntPtr hwnd, uint min, uint max, uint remove);

        private void ParkNativeWebViewBeforeClose()
        {
            if (_nativeParked || !LocusWebViewNative.Supported || (!_sentOpen && !_hasLastSent)) return;
            _nativeParked = true;
            // This is a lifetime barrier, not a rendering loop. Unity must keep
            // its HWND alive until WebView2 has moved to the Locus parking parent.
            byte[] line = Encoding.UTF8.GetBytes(JsonUtility.ToJson(BuildMessage("park", false)) + "\n");
            string pipeName = GetControlPipeName();
            using (var timeout = new System.Threading.CancellationTokenSource(200))
            using (var pipe = new NamedPipeClientStream(".", pipeName, PipeDirection.InOut, PipeOptions.Asynchronous))
            {
                var parked = Task.Run(async () =>
                {
                    try
                    {
                        await pipe.ConnectAsync(100, timeout.Token).ConfigureAwait(false);
                        await pipe.WriteAsync(line, 0, line.Length, timeout.Token).ConfigureAwait(false);
                        await pipe.FlushAsync(timeout.Token).ConfigureAwait(false);
                        byte[] reply = new byte[1];
                        return await pipe.ReadAsync(reply, 0, 1, timeout.Token).ConfigureAwait(false) == 1 && reply[0] == 1;
                    }
                    catch { return false; }
                });
                var elapsed = Stopwatch.StartNew();
                while (!parked.IsCompleted && elapsed.ElapsedMilliseconds < 250)
                {
                    // SDK parenting can send synchronous messages back to this
                    // UI thread. Peek pumps sent messages; it does not dispatch
                    // queued input, Editor updates, or arbitrary managed work.
                    NativeParkWindowMessage ignored;
                    PeekNativeParkMessage(out ignored, IntPtr.Zero, 0, 0, 0);
                    System.Threading.Thread.Sleep(1);
                }
            }
        }

        private void SendAssetDrop(DroppedAssetRef[] assetRefs)
        {
            if (assetRefs == null || assetRefs.Length == 0)
                return;

            SendControlMessage(new EmbedControlMessage
            {
                type = "assetDrop",
                windowId = _windowId,
                targetKind = _targetKind,
                targetId = _targetId,
                title = _windowTitle,
                instanceId = _instanceId,
                assetRefs = assetRefs
            }, true);
        }

        private void SendAssetDragState(bool force)
        {
            DroppedAssetRef[] assetRefs = BuildDroppedAssetRefs();
            if (assetRefs.Length == 0)
            {
                if (_lastAssetDragSignature.Length > 0)
                {
                    _lastAssetDragSignature = "";
                    _nextAssetDragStateAt = 0d;
                    SendAssetDragStateMessage(assetRefs);
                }
                _lastAssetDragSignature = "";
                return;
            }

            double now = EditorApplication.timeSinceStartup;
            string signature = BuildAssetRefsSignature(assetRefs);
            if (!force && string.Equals(signature, _lastAssetDragSignature, StringComparison.Ordinal) && now < _nextAssetDragStateAt)
                return;

            _lastAssetDragSignature = signature;
            _nextAssetDragStateAt = now + AssetDragStateRefreshSeconds;
            SendAssetDragStateMessage(assetRefs);
        }

        private void SendAssetDragStateMessage(DroppedAssetRef[] assetRefs)
        {
            if (assetRefs == null || _assetDragStateSendInFlight)
                return;

            string json = JsonUtility.ToJson(new EmbedControlMessage
            {
                type = "assetDrag",
                windowId = _windowId,
                targetKind = _targetKind,
                targetId = _targetId,
                title = _windowTitle,
                instanceId = _instanceId,
                assetRefs = assetRefs
            });
            string pipeName = GetControlPipeName();
            _assetDragStateSendInFlight = true;

            Task.Run(() =>
            {
                try
                {
                    WritePipeLine(pipeName, json);
                }
                catch
                {
                    DisconnectPipe();
                }
                finally
                {
                    _assetDragStateSendInFlight = false;
                }
            });
        }

        internal static void PublishCurrentUnityAssetDragState(bool force)
        {
            DroppedAssetRef[] assetRefs = BuildDroppedAssetRefs();
            if (assetRefs.Length == 0)
            {
                ClearPublishedUnityAssetDragState();
                return;
            }

            double now = EditorApplication.timeSinceStartup;
            string signature = BuildAssetRefsSignature(assetRefs);
            if (!force
                && string.Equals(signature, _lastGlobalAssetDragSignature, StringComparison.Ordinal)
                && now < _nextGlobalAssetDragStateAt)
                return;

            _lastGlobalAssetDragSignature = signature;
            _nextGlobalAssetDragStateAt = now + AssetDragStateRefreshSeconds;
            SendAssetDragStateMessageOnce(assetRefs);
        }

        internal static bool HasCurrentUnityDragAndDropRefs()
        {
            return HasAnyDragAndDropObjectReferences()
                || HasAnyDragAndDropPaths();
        }

        internal static void ClearPublishedUnityAssetDragState()
        {
            if (_lastGlobalAssetDragSignature.Length == 0)
                return;

            _lastGlobalAssetDragSignature = "";
            _nextGlobalAssetDragStateAt = 0d;
            SendAssetDragStateMessageOnce(EmptyDroppedAssetRefs);
        }

        private static bool HasAnyDragAndDropObjectReferences()
        {
            UnityEngine.Object[] objects = DragAndDrop.objectReferences;
            return objects != null && objects.Length > 0;
        }

        private static bool HasAnyDragAndDropPaths()
        {
            string[] paths = DragAndDrop.paths;
            return paths != null && paths.Length > 0;
        }

        private static void SendAssetDragStateMessageOnce(DroppedAssetRef[] assetRefs)
        {
            if (assetRefs == null || _globalAssetDragStateSendInFlight)
                return;

            string json = JsonUtility.ToJson(new EmbedControlMessage
            {
                type = "assetDrag",
                assetRefs = assetRefs
            });
            string pipeName = GetControlPipeName();
            _globalAssetDragStateSendInFlight = true;

            Task.Run(() =>
            {
                try
                {
                    WritePipeLineOnce(pipeName, json);
                }
                catch
                {
                }
                finally
                {
                    _globalAssetDragStateSendInFlight = false;
                }
            });
        }

        private string GetDisableCloseReason()
        {
            if (_editorQuitting)
                return CloseReasonEditorQuit;
            if (_assemblyReloadInProgress)
                return CloseReasonDomainReload;
            return CloseReasonWindowDisabled;
        }

        private EmbedControlMessage BuildMessage(string type, bool visible, string reason = "")
        {
            if (!_hasScreenRect)
                UpdateScreenRectFromPosition();

            bool selectedDockTab = IsSelectedDockTab();
            bool messageVisible = visible
                && _screenWidth > 12
                && _screenHeight > 12
                && selectedDockTab
                && !LocusWebViewNative.HasBlockingPopup(this, position);
            long parentHwnd = _lastSentParentHwnd;
            double now = EditorApplication.timeSinceStartup;
            bool forceHostProbe = !_hasLastSent
                || (selectedDockTab
                    && IsUnityProcessForeground()
                    && now >= _nextHostWindowProbeAt);
            if (!_hasLastSent || selectedDockTab)
            {
                parentHwnd = LocusWebViewNative.Supported ? LocusWebViewNative.FindOwner(this).ToInt64() : 0;
                if (forceHostProbe)
                    _nextHostWindowProbeAt = now + HostWindowProbeIntervalSeconds;
            }

            return new EmbedControlMessage
            {
                type = type,
                windowId = _windowId,
                targetKind = _targetKind,
                targetId = _targetId,
                title = _windowTitle,
                instanceId = _instanceId,
                revision = ++_controlRevision,
                x = _screenX,
                y = _screenY,
                width = _screenWidth,
                height = _screenHeight,
                visible = messageVisible,
                parentHwnd = parentHwnd,
                reason = reason ?? ""
            };
        }

        private void HandleUnityObjectDrag()
        {
            Event evt = Event.current;
            if (evt == null)
                return;
            if (evt.type != EventType.DragUpdated && evt.type != EventType.DragPerform)
                return;

            DroppedAssetRef[] assetRefs = BuildDroppedAssetRefs();
            if (assetRefs.Length == 0)
                return;

            DragAndDrop.visualMode = DragAndDropVisualMode.Link;
            if (evt.type == EventType.DragPerform)
            {
                DragAndDrop.AcceptDrag();
                SendAssetDrop(assetRefs);
            }
            evt.Use();
        }

        private static DroppedAssetRef[] BuildDroppedAssetRefs()
        {
            List<DroppedAssetRef> refs = DroppedAssetRefsScratch;
            HashSet<DroppedAssetRefKey> seen = DroppedAssetRefsSeenScratch;

            try
            {
                UnityEngine.Object[] objects = DragAndDrop.objectReferences;
                if (objects != null)
                {
                    foreach (UnityEngine.Object obj in objects)
                    {
                        DroppedAssetRef assetRef = BuildDroppedObjectRef(obj);
                        AddDroppedAssetRef(refs, seen, assetRef);
                    }
                }

                string[] paths = DragAndDrop.paths;
                if (paths != null)
                {
                    foreach (string path in paths)
                    {
                        string normalizedPath = NormalizeProjectRelativePath(path);
                        if (!IsSupportedUnityRefPath(normalizedPath))
                            continue;
                        AddDroppedAssetRef(refs, seen, new DroppedAssetRef
                        {
                            path = normalizedPath,
                            kind = "asset",
                            name = Path.GetFileNameWithoutExtension(normalizedPath),
                            typeLabel = "",
                            source = "unity"
                        });
                    }
                }

                return refs.Count == 0 ? EmptyDroppedAssetRefs : refs.ToArray();
            }
            finally
            {
                refs.Clear();
                seen.Clear();
            }
        }

        private static DroppedAssetRef[] BuildSelectedAssetRefs()
        {
            List<DroppedAssetRef> refs = SelectedAssetRefsScratch;
            HashSet<DroppedAssetRefKey> seen = SelectedAssetRefsSeenScratch;

            try
            {
                UnityEngine.Object[] objects = Selection.objects;
                if (objects != null)
                {
                    foreach (UnityEngine.Object obj in objects)
                    {
                        DroppedAssetRef assetRef = BuildDroppedObjectRef(obj);
                        AddDroppedAssetRef(refs, seen, assetRef);
                    }
                }

                string[] assetGuids = Selection.assetGUIDs;
                if (assetGuids != null)
                {
                    foreach (string guid in assetGuids)
                    {
                        string path = NormalizeUnityPath(AssetDatabase.GUIDToAssetPath(guid));
                        if (!IsSupportedUnityRefPath(path))
                            continue;

                        UnityEngine.Object obj = AssetDatabase.LoadMainAssetAtPath(path);
                        AddDroppedAssetRef(refs, seen, new DroppedAssetRef
                        {
                            path = path,
                            kind = "asset",
                            name = obj != null ? obj.name : Path.GetFileNameWithoutExtension(path),
                            typeLabel = obj != null ? obj.GetType().Name : "",
                            source = "unity"
                        });
                    }
                }

                return refs.Count == 0 ? EmptyDroppedAssetRefs : refs.ToArray();
            }
            finally
            {
                refs.Clear();
                seen.Clear();
            }
        }

        private static string BuildAssetRefsSignature(DroppedAssetRef[] assetRefs)
        {
            if (assetRefs == null || assetRefs.Length == 0)
                return "";

            StringBuilder sb = new StringBuilder(assetRefs.Length * 64);
            foreach (DroppedAssetRef assetRef in assetRefs)
            {
                if (assetRef == null)
                    continue;
                sb.Append(assetRef.kind).Append('\n').Append(assetRef.path).Append('\n');
            }
            return sb.ToString();
        }

        private static DroppedAssetRef[] SanitizeOutboundAssetDragRefs(DroppedAssetRef[] assetRefs)
        {
            if (assetRefs == null || assetRefs.Length == 0)
                return EmptyDroppedAssetRefs;

            List<DroppedAssetRef> sanitized = SanitizedAssetRefsScratch;
            HashSet<DroppedAssetRefKey> seen = SanitizedAssetRefsSeenScratch;

            try
            {
                foreach (DroppedAssetRef assetRef in assetRefs)
                {
                    if (assetRef == null)
                        continue;

                    string path = NormalizeUnityPath(assetRef.path);
                    string kind = (assetRef.kind ?? "").Trim();
                    if (string.IsNullOrEmpty(path) || (kind != "asset" && kind != "sceneObject"))
                        continue;

                    if (!seen.Add(new DroppedAssetRefKey(kind, path)))
                        continue;

                    sanitized.Add(new DroppedAssetRef
                    {
                        path = path,
                        kind = kind,
                        name = (assetRef.name ?? "").Trim(),
                        typeLabel = (assetRef.typeLabel ?? "").Trim(),
                        source = (assetRef.source ?? "").Trim()
                    });
                }

                return sanitized.Count == 0 ? EmptyDroppedAssetRefs : sanitized.ToArray();
            }
            finally
            {
                sanitized.Clear();
                seen.Clear();
            }
        }

        private static DroppedAssetRef BuildDroppedObjectRef(UnityEngine.Object obj)
        {
            if (obj == null)
                return null;

            string assetPath = NormalizeUnityPath(AssetDatabase.GetAssetPath(obj));
            if (IsSupportedUnityRefPath(assetPath))
            {
                return new DroppedAssetRef
                {
                    path = assetPath,
                    kind = "asset",
                    name = obj.name ?? Path.GetFileNameWithoutExtension(assetPath),
                    typeLabel = obj.GetType().Name,
                    source = "unity"
                };
            }

            GameObject gameObject = obj as GameObject;
            if (gameObject == null)
            {
                Component component = obj as Component;
                if (component != null)
                    gameObject = component.gameObject;
            }

            if (gameObject == null || !gameObject.scene.IsValid())
                return null;

            string scenePath = NormalizeUnityPath(gameObject.scene.path);
            if (string.IsNullOrEmpty(scenePath))
                return null;

            string hierarchyPath = BuildHierarchyPath(gameObject.transform);
            if (string.IsNullOrEmpty(hierarchyPath))
                return null;

            return new DroppedAssetRef
            {
                path = scenePath + "/" + hierarchyPath,
                kind = "sceneObject",
                name = gameObject.name,
                typeLabel = "GameObject",
                source = "unity"
            };
        }

        private static void AddDroppedAssetRef(
            List<DroppedAssetRef> refs,
            HashSet<DroppedAssetRefKey> seen,
            DroppedAssetRef assetRef)
        {
            if (assetRef == null || string.IsNullOrEmpty(assetRef.path))
                return;

            if (seen.Add(new DroppedAssetRefKey(assetRef.kind, assetRef.path)))
                refs.Add(assetRef);
        }

        private static string BuildHierarchyPath(Transform transform)
        {
            if (transform == null)
                return "";

            List<string> parts = new List<string>();
            Transform current = transform;
            while (current != null)
            {
                parts.Add(current.name);
                current = current.parent;
            }
            parts.Reverse();
            return string.Join("/", parts.ToArray());
        }

        private static string NormalizeProjectRelativePath(string path)
        {
            string normalized = NormalizeUnityPath(path);
            if (string.IsNullOrEmpty(normalized))
                return "";

            DirectoryInfo projectRootInfo = Directory.GetParent(Application.dataPath);
            if (projectRootInfo == null)
                return normalized;

            string projectRoot = projectRootInfo.FullName.Replace('\\', '/');
            if (normalized.StartsWith(projectRoot + "/", StringComparison.OrdinalIgnoreCase))
                normalized = normalized.Substring(projectRoot.Length + 1);

            return NormalizeUnityPath(normalized);
        }

        private static string NormalizeUnityPath(string path)
        {
            return string.IsNullOrEmpty(path)
                ? ""
                : path.Trim().Replace('\\', '/').TrimEnd('/');
        }

        private static bool IsSupportedUnityRefPath(string path)
        {
            return path.StartsWith("Assets/", StringComparison.OrdinalIgnoreCase)
                || path.StartsWith("Packages/", StringComparison.OrdinalIgnoreCase)
                || path.StartsWith("ProjectSettings/", StringComparison.OrdinalIgnoreCase);
        }

        private bool ShouldSendMessage(EmbedControlMessage message)
        {
            if (!_sentOpen || !_hasLastSent || _failedSends > 0)
                return true;

            if (EditorApplication.timeSinceStartup >= _nextHeartbeatAt)
                return true;

            return message.x != _lastSentX
                || message.y != _lastSentY
                || message.width != _lastSentWidth
                || message.height != _lastSentHeight
                || message.visible != _lastSentVisible
                || message.parentHwnd != _lastSentParentHwnd;
        }

        private void RecordLastSent(EmbedControlMessage message)
        {
            _hasLastSent = true;
            _lastSentX = message.x;
            _lastSentY = message.y;
            _lastSentWidth = message.width;
            _lastSentHeight = message.height;
            _lastSentVisible = message.visible;
            _lastSentParentHwnd = message.parentHwnd;
        }

        private void UpdateScreenRectFromGUI()
        {
            _pixelsPerPoint = EditorGUIUtility.pixelsPerPoint;
            Vector2 topLeft = GUIUtility.GUIToScreenPoint(Vector2.zero);
            Vector2 bottomRight = GUIUtility.GUIToScreenPoint(new Vector2(
                position.width,
                position.height));
            StoreScreenRect(topLeft, bottomRight);
        }

        private void UpdateScreenRectFromPosition()
        {
            Vector2 topLeft = new Vector2(position.x, position.y);
            Vector2 bottomRight = new Vector2(position.xMax, position.yMax);
            StoreScreenRect(topLeft, bottomRight);
        }

        private void StoreScreenRect(Vector2 topLeft, Vector2 bottomRight)
        {
            float scale = _pixelsPerPoint;
            int nextX = Mathf.RoundToInt(topLeft.x * scale);
            int nextY = Mathf.RoundToInt(topLeft.y * scale);
            int nextWidth = Mathf.Max(1, Mathf.RoundToInt((bottomRight.x - topLeft.x) * scale));
            int nextHeight = Mathf.Max(1, Mathf.RoundToInt((bottomRight.y - topLeft.y) * scale));
            bool changed = !_hasScreenRect
                || _screenX != nextX
                || _screenY != nextY
                || _screenWidth != nextWidth
                || _screenHeight != nextHeight;

            _screenX = nextX;
            _screenY = nextY;
            _screenWidth = nextWidth;
            _screenHeight = nextHeight;
            _hasScreenRect = true;

            if (changed)
                MarkResizeSyncBoost();
        }

        private void MarkResizeSyncBoost()
        {
            double now = EditorApplication.timeSinceStartup;
            _resizeBoostUntil = Math.Max(_resizeBoostUntil, now + ResizeBoostDurationSeconds);
            if (_nextSyncAt > now)
                _nextSyncAt = now;
        }

        private bool IsResizeSyncBoostActive(double now)
        {
            return now < _resizeBoostUntil;
        }

        private void SendControlMessage(EmbedControlMessage message, bool force)
        {
            if (_sendInFlight && !force)
                return;

            string json = JsonUtility.ToJson(message);
            string pipeName = GetControlPipeName();
            _sendInFlight = true;
            bool isGeometryMessage = message.type == "open" || message.type == "update";
            bool isAssetDropMessage = message.type == "assetDrop";

            Task.Run(() =>
            {
                try
                {
                    WritePipeLine(pipeName, json);

                    if (isGeometryMessage)
                    {
                        _sentOpen = true;
                        RecordLastSent(message);
                        _failedSends = 0;
                    }
                    else if (isAssetDropMessage)
                    {
                        _failedSends = 0;
                        _statusMessage = "Asset reference sent.";
                    }
                }
                catch (Exception ex)
                {
                    DisconnectPipe();
                    if (isGeometryMessage)
                    {
                        int failures = _failedSends + 1;
                        _failedSends = failures;
                        _statusMessage = "正在连接 Locus…";
                        _webViewError = ex.Message;
                    }
                }
                finally
                {
                    _sendInFlight = false;
                }
            });
        }

        private void WritePipeLine(string pipeName, string json)
        {
            if (LocusBridge.NativeOverlayConnect(pipeName) && LocusBridge.NativeOverlayPush(json))
                return;

            throw new IOException("Native overlay client is unavailable.");
        }

        private static LocusFileDropRef[] BuildLocalFileDropRefs(
            IReadOnlyList<LocusFileAttachment> attachments)
        {
            List<LocusFileDropRef> files = new List<LocusFileDropRef>(attachments.Count);
            HashSet<string> seen = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            for (int index = 0; index < attachments.Count; index++)
            {
                LocusFileAttachment attachment = attachments[index];
                string rawPath = attachment == null ? "" : attachment.Path.Trim();
                if (string.IsNullOrEmpty(rawPath))
                    continue;

                string fullPath;
                try
                {
                    fullPath = Path.GetFullPath(rawPath);
                }
                catch
                {
                    continue;
                }

                bool isDir = Directory.Exists(fullPath);
                if (!isDir && !File.Exists(fullPath))
                    continue;
                if (!seen.Add(fullPath))
                    continue;

                string trimmedPath = fullPath.TrimEnd(
                    Path.DirectorySeparatorChar,
                    Path.AltDirectorySeparatorChar);
                string name = attachment.Name.Trim();
                if (string.IsNullOrEmpty(name))
                    name = Path.GetFileName(trimmedPath);

                files.Add(new LocusFileDropRef
                {
                    path = fullPath,
                    name = name,
                    typeLabel = attachment.TypeLabel.Trim(),
                    isDir = isDir,
                    source = string.IsNullOrWhiteSpace(attachment.Source)
                        ? "unity"
                        : attachment.Source.Trim()
                });
            }
            return files.ToArray();
        }

        private static void WritePipeLineOnce(string pipeName, string json)
        {
            if (LocusBridge.NativeOverlayConnect(pipeName) && LocusBridge.NativeOverlayPush(json))
                return;

            throw new IOException("Native overlay client is unavailable.");
        }

        private void DisconnectPipe()
        {
        }

        private void DrawPlaceholder()
        {
            Rect rect = new Rect(0f, 0f, position.width, position.height);
            Color bg = EditorGUIUtility.isProSkin
                ? new Color(0.18f, 0.18f, 0.18f, 1f)
                : new Color(0.78f, 0.78f, 0.78f, 1f);
            EditorGUI.DrawRect(rect, bg);

            Rect titleRect = new Rect(8f, 5f, Mathf.Max(0f, rect.width - 16f), 16f);
            Rect inner = new Rect(
                14f,
                28f,
                Mathf.Max(0f, rect.width - 28f),
                rect.height - 38f);
            Rect statusRect = new Rect(inner.x, titleRect.yMax + 8f, inner.width, 34f);
            Rect buttonRect = new Rect(inner.x, statusRect.yMax + 8f, Mathf.Min(116f, inner.width), 24f);

            GUI.Label(titleRect, _windowTitle, EditorStyles.boldLabel);
            GUI.Label(statusRect, _statusMessage, EditorStyles.wordWrappedLabel);

            if (ShouldShowStartButton())
            {
                using (new EditorGUI.DisabledScope(_desktopLaunchInFlight))
                {
                    if (GUI.Button(buttonRect, _desktopLaunchInFlight ? "启动中..." : "启动 Locus"))
                        StartLocusDesktop();
                }
            }
            else if (_webViewState == "disconnected" || (_webViewState == "error" && _webViewError != "host-recovering" && _webViewError != "host-restart-required"))
            {
                if (GUI.Button(buttonRect, "重新连接")) RetryWebView();
            }
            if (_webViewState != "ready")
            {
                var detailsRect = new Rect(inner.x, buttonRect.yMax + 10f, inner.width, 18f);
                _showConnectionDetails = EditorGUI.Foldout(detailsRect, _showConnectionDetails, "连接详情", true);
                if (_showConnectionDetails)
                {
                    string details = GetFullControlPipeName() + "\n" + GetDesktopExecutablePathText() + "\n" + _webViewError;
                    EditorGUI.SelectableLabel(new Rect(inner.x, detailsRect.yMax + 4f, inner.width, Mathf.Max(30f, rect.height - detailsRect.yMax - 12f)), details, EditorStyles.wordWrappedMiniLabel);
                }
            }
        }

        private void RefreshDesktopState(bool force)
        {
            double now = EditorApplication.timeSinceStartup;
            if (!force && now < _nextDesktopProbeAt)
                return;

            _nextDesktopProbeAt = now + DesktopProbeIntervalSeconds;

            if (force)
            {
                _desktopInstall = ResolveDesktopInstall(_desktopInstall);
                _desktopProcessRunning = IsLocusDesktopProcessRunning(_desktopInstall.ExecutablePath);
                return;
            }

            // While the overlay pipe link is healthy, Locus desktop must be the
            // connected pipe server, so the registry and process probes can be skipped.
            if (_sentOpen && _failedSends == 0 && _webViewState != "disconnected")
            {
                _desktopProcessRunning = true;
                return;
            }

            if (_desktopProbeInFlight)
                return;

            _desktopProbeInFlight = true;
            LocusDesktopInstall knownInstall = _desktopInstall;
            Task.Run(() =>
            {
                try
                {
                    LocusDesktopInstall install = ResolveDesktopInstall(knownInstall);
                    bool running = IsLocusDesktopProcessRunning(install.ExecutablePath);
                    _desktopInstall = install;
                    _desktopProcessRunning = running;
                }
                catch
                {
                }
                finally
                {
                    _desktopProbeInFlight = false;
                }
            });
        }

        private static LocusDesktopInstall ResolveDesktopInstall(LocusDesktopInstall known)
        {
            if (known != null
                && known.IsInstalled
                && !string.IsNullOrEmpty(known.ExecutablePath)
                && File.Exists(known.ExecutablePath))
                return known;

            return FindLocusDesktopInstall();
        }

        private bool ShouldShowStartButton()
        {
            return _desktopInstall.IsInstalled && !_desktopProcessRunning;
        }

        private string GetDesktopExecutablePathText()
        {
            if (!_desktopInstall.IsInstalled || string.IsNullOrEmpty(_desktopInstall.ExecutablePath))
                return "";

            return "EXE: " + _desktopInstall.ExecutablePath;
        }

        private void StartLocusDesktop()
        {
            if (_desktopLaunchInFlight)
                return;

            RefreshDesktopState(true);
            if (!_desktopInstall.IsInstalled)
            {
                _statusMessage = "Locus desktop install was not found.";
                return;
            }

            if (_desktopProcessRunning)
            {
                _statusMessage = "Locus desktop is running.";
                SendOpenOrUpdate(true);
                return;
            }

            string executablePath = _desktopInstall.ExecutablePath;
            if (string.IsNullOrEmpty(executablePath) || !File.Exists(executablePath))
            {
                _statusMessage = "Locus desktop executable was not found.";
                return;
            }

            _desktopLaunchInFlight = true;
            _statusMessage = "Starting Locus desktop: " + executablePath;

            Task.Run(async () =>
            {
                try
                {
                    ProcessStartInfo startInfo = new ProcessStartInfo
                    {
                        FileName = executablePath,
                        WorkingDirectory = Path.GetDirectoryName(executablePath),
                        UseShellExecute = true
                    };

                    Process.Start(startInfo);
                    _desktopProcessRunning = true;
                    await Task.Delay(2000);
                }
                catch (Exception ex)
                {
                    _statusMessage = "Failed to start Locus desktop: " + ex.Message;
                }
                finally
                {
                    _desktopLaunchInFlight = false;
                }
            });
        }

        private static LocusDesktopInstall FindLocusDesktopInstall()
        {
#if UNITY_EDITOR_WIN
            string executablePath = FindWindowsLocusExecutable();
            if (!string.IsNullOrEmpty(executablePath))
                return new LocusDesktopInstall(true, executablePath);
#endif

            return LocusDesktopInstall.NotFound;
        }

        private static bool IsLocusDesktopProcessRunning(string executablePath)
        {
            string processName = "locus";
            if (!string.IsNullOrEmpty(executablePath))
            {
                try
                {
                    string fileName = Path.GetFileNameWithoutExtension(executablePath);
                    if (!string.IsNullOrEmpty(fileName))
                        processName = fileName;
                }
                catch
                {
                }
            }

            if (HasProcessByName(processName))
                return true;

            return !string.Equals(processName, "locus", StringComparison.OrdinalIgnoreCase)
                && HasProcessByName("locus");
        }

        private static bool HasProcessByName(string processName)
        {
            if (string.IsNullOrEmpty(processName))
                return false;

            try
            {
                Process[] processes = Process.GetProcessesByName(processName);
                bool found = processes.Length > 0;
                for (int i = 0; i < processes.Length; i++)
                    processes[i].Dispose();
                return found;
            }
            catch
            {
                return false;
            }
        }

#if UNITY_EDITOR_WIN
        private static string FindWindowsLocusExecutable()
        {
            foreach (string path in GetWindowsRegistryExecutableCandidates())
            {
                string normalized = NormalizeLocusExecutablePath(path);
                if (!string.IsNullOrEmpty(normalized))
                    return normalized;
            }

            foreach (string path in GetWindowsFileSystemExecutableCandidates())
            {
                string normalized = NormalizeLocusExecutablePath(path);
                if (!string.IsNullOrEmpty(normalized))
                    return normalized;
            }

            return "";
        }

        private static IEnumerable<string> GetWindowsRegistryExecutableCandidates()
        {
            List<string> candidates = new List<string>();

            foreach (RegistryHive hive in new[] { RegistryHive.CurrentUser, RegistryHive.LocalMachine })
            {
                foreach (RegistryView view in new[] { RegistryView.Registry64, RegistryView.Registry32 })
                {
                    RegistryKey baseKey = null;
                    try
                    {
                        baseKey = RegistryKey.OpenBaseKey(hive, view);
                    }
                    catch
                    {
                    }

                    if (baseKey == null)
                        continue;

                    try
                    {
                        AddWindowsRegistryExecutableCandidates(candidates, baseKey);
                    }
                    finally
                    {
                        baseKey.Dispose();
                    }
                }
            }

            return candidates;
        }

        private static void AddWindowsRegistryExecutableCandidates(
            List<string> candidates,
            RegistryKey baseKey)
        {
            AddWindowsAppPathCandidates(candidates, baseKey);
            AddWindowsUninstallCandidates(candidates, baseKey);
        }

        private static void AddWindowsAppPathCandidates(
            List<string> candidates,
            RegistryKey baseKey)
        {
            using (RegistryKey key = baseKey.OpenSubKey(
                @"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\locus.exe"))
            {
                if (key == null)
                    return;

                candidates.Add(Convert.ToString(key.GetValue("")));
                candidates.Add(Convert.ToString(key.GetValue("Path")));
            }
        }

        private static void AddWindowsUninstallCandidates(
            List<string> candidates,
            RegistryKey baseKey)
        {
            using (RegistryKey uninstallKey = baseKey.OpenSubKey(
                @"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"))
            {
                if (uninstallKey == null)
                    return;

                string[] subKeyNames;
                try
                {
                    subKeyNames = uninstallKey.GetSubKeyNames();
                }
                catch
                {
                    return;
                }

                for (int i = 0; i < subKeyNames.Length; i++)
                {
                    using (RegistryKey appKey = uninstallKey.OpenSubKey(subKeyNames[i]))
                    {
                        if (appKey == null || !IsLocusUninstallEntry(appKey))
                            continue;

                        candidates.Add(Convert.ToString(appKey.GetValue("DisplayIcon")));
                        candidates.Add(Convert.ToString(appKey.GetValue("InstallLocation")));
                    }
                }
            }
        }

        private static bool IsLocusUninstallEntry(RegistryKey appKey)
        {
            string displayName = Convert.ToString(appKey.GetValue("DisplayName")) ?? "";
            string publisher = Convert.ToString(appKey.GetValue("Publisher")) ?? "";

            if (string.Equals(displayName, "locus", StringComparison.OrdinalIgnoreCase))
                return true;

            return displayName.IndexOf("Locus", StringComparison.OrdinalIgnoreCase) >= 0
                && publisher.IndexOf("FarLocus", StringComparison.OrdinalIgnoreCase) >= 0;
        }

        private static IEnumerable<string> GetWindowsFileSystemExecutableCandidates()
        {
            string localAppData = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
            string programFiles = Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles);
            string programFilesX86 = Environment.GetFolderPath(Environment.SpecialFolder.ProgramFilesX86);

            foreach (string root in new[] { localAppData, programFiles, programFilesX86 })
            {
                if (string.IsNullOrEmpty(root))
                    continue;

                yield return Path.Combine(root, "locus", "locus.exe");
                yield return Path.Combine(root, "Locus", "locus.exe");
                yield return Path.Combine(root, "Programs", "locus", "locus.exe");
                yield return Path.Combine(root, "Programs", "Locus", "locus.exe");
            }
        }

        private static string NormalizeLocusExecutablePath(string rawPath)
        {
            string path = ExtractWindowsPath(rawPath);
            if (string.IsNullOrEmpty(path))
                return "";

            try
            {
                path = Environment.ExpandEnvironmentVariables(path);

                if (Directory.Exists(path))
                    path = Path.Combine(path, "locus.exe");

                if (!File.Exists(path))
                    return "";

                if (!string.Equals(Path.GetFileName(path), "locus.exe", StringComparison.OrdinalIgnoreCase))
                    return "";

                return Path.GetFullPath(path);
            }
            catch
            {
                return "";
            }
        }

        private static string ExtractWindowsPath(string rawPath)
        {
            if (string.IsNullOrEmpty(rawPath))
                return "";

            string path = rawPath.Trim();
            if (path.Length == 0)
                return "";

            if (path[0] == '"')
            {
                int endQuote = path.IndexOf('"', 1);
                path = endQuote > 1 ? path.Substring(1, endQuote - 1) : path.Trim('"');
            }
            else
            {
                int exeIndex = path.IndexOf(".exe", StringComparison.OrdinalIgnoreCase);
                if (exeIndex >= 0)
                    path = path.Substring(0, exeIndex + 4);
            }

            int iconSuffixIndex = path.LastIndexOf(',');
            if (iconSuffixIndex > 0)
                path = path.Substring(0, iconSuffixIndex);

            return path.Trim();
        }
#endif

        private static long GetUnityHostHwnd(
            int screenX,
            int screenY,
            int width,
            int height,
            long cachedHwnd,
            bool forceProbe)
        {
#if UNITY_EDITOR_WIN
            IntPtr cached = new IntPtr(cachedHwnd);
            if (!forceProbe && IsUnityHostWindowForRect(cached, screenX, screenY, width, height))
                return cachedHwnd;

            IntPtr host = FindUnityHostWindowForRect(screenX, screenY, width, height);
            if (host != IntPtr.Zero)
                return host.ToInt64();
#endif

            return GetUnityMainHwnd();
        }

        private static bool IsUnityProcessForeground()
        {
#if UNITY_EDITOR_WIN
            IntPtr foreground = GetForegroundWindow();
            if (foreground == IntPtr.Zero)
                return false;
            uint processId;
            GetWindowThreadProcessId(foreground, out processId);
            return processId == (uint)Process.GetCurrentProcess().Id;
#else
            return true;
#endif
        }

        private static long GetUnityMainHwnd()
        {
            IntPtr hwnd = IntPtr.Zero;

            try
            {
                hwnd = Process.GetCurrentProcess().MainWindowHandle;
            }
            catch
            {
            }

            if (hwnd == IntPtr.Zero)
                hwnd = GetActiveWindow();

            if (hwnd != IntPtr.Zero)
            {
                IntPtr root = GetAncestor(hwnd, 2);
                if (root != IntPtr.Zero)
                    hwnd = root;
            }

            return hwnd.ToInt64();
        }

#if UNITY_EDITOR_WIN
        private static IntPtr FindUnityHostWindowForRect(int screenX, int screenY, int width, int height)
        {
            if (width <= 0 || height <= 0)
                return IntPtr.Zero;

            uint unityProcessId = (uint)Process.GetCurrentProcess().Id;
            NativeRect target = new NativeRect
            {
                left = screenX,
                top = screenY,
                right = screenX + width,
                bottom = screenY + height
            };
            IntPtr bestHwnd = IntPtr.Zero;
            long bestIntersection = 0;
            long bestArea = long.MaxValue;

            EnumWindows(delegate (IntPtr hwnd, IntPtr lParam)
            {
                if (!IsWindowVisible(hwnd))
                    return true;

                uint processId;
                GetWindowThreadProcessId(hwnd, out processId);
                if (processId != unityProcessId)
                    return true;

                NativeRect rect;
                if (!GetWindowRect(hwnd, out rect))
                    return true;

                long intersection = IntersectionArea(target, rect);
                if (intersection <= 0)
                    return true;

                long area = RectArea(rect);
                if (intersection > bestIntersection
                    || (intersection == bestIntersection && area < bestArea))
                {
                    bestHwnd = hwnd;
                    bestIntersection = intersection;
                    bestArea = area;
                }

                return true;
            }, IntPtr.Zero);

            return bestHwnd;
        }

        private static bool IsUnityHostWindowForRect(
            IntPtr hwnd,
            int screenX,
            int screenY,
            int width,
            int height)
        {
            if (hwnd == IntPtr.Zero || width <= 0 || height <= 0 || !IsWindowVisible(hwnd))
                return false;

            uint processId;
            GetWindowThreadProcessId(hwnd, out processId);
            if (processId != (uint)Process.GetCurrentProcess().Id)
                return false;

            NativeRect rect;
            if (!GetWindowRect(hwnd, out rect))
                return false;
            NativeRect target = new NativeRect
            {
                left = screenX,
                top = screenY,
                right = screenX + width,
                bottom = screenY + height
            };
            return IntersectionArea(target, rect) > 0;
        }

        private static long IntersectionArea(NativeRect a, NativeRect b)
        {
            int left = Math.Max(a.left, b.left);
            int top = Math.Max(a.top, b.top);
            int right = Math.Min(a.right, b.right);
            int bottom = Math.Min(a.bottom, b.bottom);
            if (right <= left || bottom <= top)
                return 0;
            return (long)(right - left) * (bottom - top);
        }

        private static long RectArea(NativeRect rect)
        {
            int width = Math.Max(0, rect.right - rect.left);
            int height = Math.Max(0, rect.bottom - rect.top);
            return (long)width * height;
        }
#endif

        private static string GetProjectPath()
        {
            try
            {
                DirectoryInfo projectDir = Directory.GetParent(Application.dataPath);
                return projectDir != null ? projectDir.FullName : "";
            }
            catch
            {
                return "";
            }
        }

        private static string GetControlPipeName()
        {
            string projectPath = GetProjectPath();
            string sanitized = string.IsNullOrEmpty(projectPath)
                ? "unknown"
                : projectPath
                    .TrimEnd('\\', '/')
                    .Replace('\\', '_')
                    .Replace('/', '_')
                    .Replace(':', '_')
                    .Replace(' ', '_');

            return PipeNamePrefix + sanitized;
        }

        private static string GetFullControlPipeName()
        {
            return FullPipeNamePrefix + GetControlPipeName();
        }

        private static GUIContent CreateTitleContent(string title)
        {
            return new GUIContent(string.IsNullOrEmpty(title) ? "Locus" : title, GetTitleIcon());
        }

        private static Texture2D GetTitleIcon()
        {
            if (_titleIcon != null)
                return _titleIcon;

            _titleIcon = new Texture2D(16, 16, TextureFormat.RGBA32, false)
            {
                hideFlags = HideFlags.HideAndDontSave,
                filterMode = FilterMode.Point,
                wrapMode = TextureWrapMode.Clamp
            };

            Color clear = new Color(0f, 0f, 0f, 0f);
            Color line = EditorGUIUtility.isProSkin
                ? new Color(0.78f, 0.82f, 0.88f, 1f)
                : new Color(0.18f, 0.22f, 0.28f, 1f);
            Color accent = EditorGUIUtility.isProSkin
                ? new Color(0.46f, 0.63f, 0.95f, 1f)
                : new Color(0.18f, 0.36f, 0.72f, 1f);

            Color[] pixels = new Color[16 * 16];
            for (int i = 0; i < pixels.Length; i++)
                pixels[i] = clear;

            DrawIconCircle(pixels, 5, 8, 3, line);
            DrawIconCircle(pixels, 11, 8, 3, line);
            DrawIconLine(pixels, 6, 7, 10, 9, accent);
            DrawIconLine(pixels, 6, 9, 10, 7, accent);

            _titleIcon.SetPixels(pixels);
            _titleIcon.Apply(false, true);
            return _titleIcon;
        }

        private static void DrawIconCircle(Color[] pixels, int cx, int cy, int radius, Color color)
        {
            int radiusSquared = radius * radius;
            int innerSquared = (radius - 1) * (radius - 1);
            for (int y = cy - radius; y <= cy + radius; y++)
            {
                for (int x = cx - radius; x <= cx + radius; x++)
                {
                    int dx = x - cx;
                    int dy = y - cy;
                    int distanceSquared = dx * dx + dy * dy;
                    if (distanceSquared <= radiusSquared && distanceSquared >= innerSquared)
                        SetIconPixel(pixels, x, y, color);
                }
            }
        }

        private static void DrawIconLine(Color[] pixels, int x0, int y0, int x1, int y1, Color color)
        {
            int dx = Mathf.Abs(x1 - x0);
            int dy = -Mathf.Abs(y1 - y0);
            int sx = x0 < x1 ? 1 : -1;
            int sy = y0 < y1 ? 1 : -1;
            int error = dx + dy;

            while (true)
            {
                SetIconPixel(pixels, x0, y0, color);
                if (x0 == x1 && y0 == y1)
                    break;

                int doubledError = 2 * error;
                if (doubledError >= dy)
                {
                    error += dy;
                    x0 += sx;
                }

                if (doubledError <= dx)
                {
                    error += dx;
                    y0 += sy;
                }
            }
        }

        private static void SetIconPixel(Color[] pixels, int x, int y, Color color)
        {
            if (x < 0 || x >= 16 || y < 0 || y >= 16)
                return;

            pixels[y * 16 + x] = color;
        }

        private bool IsSelectedDockTab()
        {
            try
            {
                FieldInfo parentField = typeof(EditorWindow).GetField(
                    "m_Parent",
                    BindingFlags.Instance | BindingFlags.NonPublic);
                object parent = parentField != null ? parentField.GetValue(this) : null;
                if (parent == null)
                    return true;

                PropertyInfo actualViewProperty = parent.GetType().GetProperty(
                    "actualView",
                    BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic);
                object actualView = actualViewProperty != null
                    ? actualViewProperty.GetValue(parent, null)
                    : null;

                return actualView == null || ReferenceEquals(actualView, this);
            }
            catch
            {
                return true;
            }
        }

        [DllImport("user32.dll")]
        private static extern IntPtr GetActiveWindow();

        [DllImport("user32.dll")]
        private static extern IntPtr GetForegroundWindow();

        [DllImport("user32.dll")]
        private static extern IntPtr GetAncestor(IntPtr hwnd, uint gaFlags);

#if UNITY_EDITOR_WIN
        private delegate bool EnumWindowsProc(IntPtr hwnd, IntPtr lParam);

        [StructLayout(LayoutKind.Sequential)]
        private struct NativeRect
        {
            public int left;
            public int top;
            public int right;
            public int bottom;
        }

        [DllImport("user32.dll")]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);

        [DllImport("user32.dll")]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool IsWindowVisible(IntPtr hWnd);

        [DllImport("user32.dll")]
        private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);

        [DllImport("user32.dll")]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool GetWindowRect(IntPtr hWnd, out NativeRect lpRect);
#endif
    }
}
