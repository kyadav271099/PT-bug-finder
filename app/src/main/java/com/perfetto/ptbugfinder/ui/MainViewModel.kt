package com.perfetto.ptbugfinder.ui

import android.app.Activity
import android.app.Application
import android.content.ClipData
import android.content.ClipboardManager
import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.os.TransactionTooLargeException
import android.provider.OpenableColumns
import android.util.Log
import androidx.compose.runtime.Immutable
import androidx.core.content.FileProvider
import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.viewModelScope
import com.perfetto.ptbugfinder.PTBugFinderApp
import com.perfetto.ptbugfinder.compat.LocalNetworkPermissionHelper
import com.perfetto.ptbugfinder.nativebridge.AiStreamCallback
import com.perfetto.ptbugfinder.nativebridge.NativeRendererBridge
import com.perfetto.ptbugfinder.nativebridge.NativeRustBridge
import com.perfetto.ptbugfinder.storage.SecureKeyStore
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.Locale
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject

enum class AppTab(val label: String) {
    TIMELINE("Timeline"),
    BUG_FINDER("Bugs"),
    SQL_PIVOT("SQL"),
    FLAMEGRAPH("Flamegraph"),
    AI_ASSISTANT("AI"),
}

/**
 * Strongly `@Immutable` list wrapper so Jetpack Compose skips unchanged `LazyColumn` scopes
 * during high-frequency state emissions and fling scrolling.
 */
@Immutable
data class ImmutableListWrapper<T>(
    val items: List<T> = emptyList(),
)

enum class TimeDisplayMode(val label: String) {
    TRACE("Trace Time"),
    BOOT("Boot Time"),
    WALL("Wall Time"),
}

enum class ExportFormatSpec(
    val wireName: String,
    val label: String,
    val mimeType: String,
    val fileExt: String,
    val description: String,
) {
    ALL_APPS_BUGS_TXT(
        "all_apps_bugs_txt",
        "All Apps Bugs (.txt)",
        "text/plain",
        "txt",
        "Plain-text report of every bug and improvement grouped by Android app package",
    ),
    SELECTED_APP_BUGS_TXT(
        "selected_app_bugs_txt",
        "App Bugs (AI Detailed .txt)",
        "text/plain",
        "txt",
        "Strict single-app AI-detailed bug & call-chain report (zero other apps)",
    ),
    AI_PROMPT("ai_prompt", "AI Fix Prompt (.md)", "text/markdown", "md", "Ready-to-paste debugging prompt with top bugs & evidence"),
    MARKDOWN("markdown_report", "Engineering Report (.md)", "text/markdown", "md", "Full Markdown bug, jank & improvement report"),
    HTML("html_report", "Dark Interactive Report (.html)", "text/html", "html", "Standalone shareable HTML report"),
    JSON("json_bundle", "Structured JSON Bundle (.json)", "application/json", "json", "Complete summary, findings & improvements"),
    CSV("csv", "CSV Table (.csv)", "text/csv", "csv", "RFC-4180 export of bugs, SQL, or pivot results"),
    CONTEXT_PACK("trimmed_context_pack", "Trimmed ±2s Context (.md)", "text/markdown", "md", "Focused window packet for pasting into any AI"),
}

enum class TokenBudgetOption(val wireName: String, val label: String) {
    COMPACT_8K("compact8_k", "8K"),
    BALANCED_24K("balanced24_k", "24K"),
    DEEP_64K("deep64_k", "64K"),
    ULTRA_128K("ultra128_k", "128K"),
}

@Immutable
data class ProcessItem(
    val upid: Long,
    val pid: Int,
    val uid: Int = 0,
    val packageName: String = "",
    val processName: String = "",
    val displayLabel: String = "",
    val isAndroidApp: Boolean = false,
    val isDebuggable: Boolean = false,
    val sliceCount: Long = 0L,
    val frameCount: Long = 0L,
    val threadCount: Long = 0L,
    val bugCount: Int = 0,
    val minTsNs: Long = 0L,
    val maxTsNs: Long = 0L,
    val appMinNs: Long = 0L,
    val appMaxNs: Long = 0L,
    val formattedStats: String = "",
    val compactStats: String = "",
    val searchKey: String = "",
) {
    /** Full Android package name first, falling back to displayLabel, processName, or PID. */
    val primaryLabel: String
        get() = packageName.ifBlank {
            displayLabel.ifBlank { processName.ifBlank { "pid:$pid" } }
        }

    /** Optional processName hint when distinct from primaryLabel. */
    val secondaryProcessHint: String?
        get() = processName.takeIf { it.isNotBlank() && it != primaryLabel }

    val effectiveMinNs: Long
        get() = if (appMinNs > 0L && appMaxNs > appMinNs) appMinNs else minTsNs

    val effectiveMaxNs: Long
        get() = if (appMinNs > 0L && appMaxNs > appMinNs) appMaxNs else maxTsNs
}

@Immutable
data class SqlPreset(val id: String, val label: String)

@Immutable
data class LoadProgressUi(
    val stageLabel: String = "",
    val formatLabel: String = "",
    val fraction: Float = 0f,
)

@Immutable
data class TraceSummaryUi(
    val displayName: String = "",
    val format: String = "",
    val fileSizeBytes: Long = 0L,
    val startTsNs: Long = 0L,
    val endTsNs: Long = 0L,
    val durationMs: Double = 0.0,
    val processCount: Long = 0L,
    val threadCount: Long = 0L,
    val trackCount: Long = 0L,
    val sliceCount: Long = 0L,
    val schedCount: Long = 0L,
    val counterCount: Long = 0L,
    val logCount: Long = 0L,
    val frameCount: Long = 0L,
    val binderCount: Long = 0L,
    val heapObjectCount: Long = 0L,
    val callstackCount: Long = 0L,
    val packetsLost: Long = 0L,
)

@Immutable
data class BugFindingUi(
    val id: String,
    val severity: String,
    val category: String,
    val title: String,
    val tsNs: Long,
    val durNs: Long,
    val threadName: String,
    val tid: Int,
    val sliceId: Long?,
    val evidenceSummary: String,
    val rootCause: String,
    val improvementAction: String,
    val formattedTime: String = "",
    val formattedDur: String = "",
    val shortSubtitle: String = "",
    val badgeLabel: String = "",
    val expandedContextLabel: String = "",
)

@Immutable
data class ImprovementUi(
    val rank: Int,
    val category: String,
    val priority: String,
    val title: String,
    val findingCount: Int,
    val totalImpactMs: Double,
    val action: String,
    val formattedHeader: String = "",
)

@Immutable
data class AnalysisReportUi(
    val healthScore: Int = 100,
    val totalFindings: Int = 0,
    val criticalCount: Int = 0,
    val highCount: Int = 0,
    val mediumCount: Int = 0,
    val lowCount: Int = 0,
    val findings: List<BugFindingUi> = emptyList(),
    val improvements: List<ImprovementUi> = emptyList(),
)

@Immutable
data class SqlResultUi(
    val columns: List<String> = emptyList(),
    val rows: List<List<String>> = emptyList(),
    val elapsedMs: Double = 0.0,
    val truncated: Boolean = false,
    val rowCount: Int = 0,
    val error: String? = null,
)

@Immutable
data class PivotRowUi(
    val groupKey: String,
    val count: Long,
    val sumDurMs: Double,
    val avgDurMs: Double,
    val maxDurMs: Double,
    val p95DurMs: Double,
    val selfTimeMs: Double,
)

@Immutable
data class SliceDetailUi(
    val id: Long,
    val name: String,
    val category: String,
    val tsNs: Long,
    val durMs: Double,
    val selfDurMs: Double,
    val depth: Int,
    val threadName: String,
    val tid: Int,
    val processName: String,
    val args: List<Pair<String, String>>,
    val formattedMetrics: String = "",
)

@Immutable
data class SearchHitUi(
    val kind: String,
    val id: Long,
    val tsNs: Long,
    val durMs: Double,
    val label: String,
    val detail: String,
)

@Immutable
data class AiProviderPreset(
    val id: String,
    val displayName: String,
    val protocol: String,
    val defaultBaseUrl: String,
    val defaultModel: String,
    val sampleModels: List<String>,
    val isLocal: Boolean = false,
)

@Immutable
data class AiModelUi(
    val id: String,
    val displayName: String,
    val isFree: Boolean = false,
)

@Immutable
data class PerfHudUi(
    val fps: Float = 0f,
    val cpuMs: Float = 0f,
    val gpuMs: Float = 0f,
    val thermalHeadroom: Float = -1f,
    val targetHz: Float = 0f,
    val drawCalls: Int = 0,
    val visibleRects: Int = 0,
    val coalescedSlices: Int = 0,
    val vkVersion: String = "—",
    val hostImageCopy: Boolean = false,
    val thermallyThrottled: Boolean = false,
)

@Immutable
data class MainUiState(
    val activeTab: AppTab = AppTab.TIMELINE,
    val rustAvailable: Boolean = NativeRustBridge.isLoaded,
    val cppAvailable: Boolean = NativeRendererBridge.isLoaded,
    val runtimePageBytes: Long = 0L,
    val traceHandle: Long = -1L,
    val isLoadingTrace: Boolean = false,
    val loadError: String? = null,
    val summary: TraceSummaryUi? = null,
    val processes: List<ProcessItem> = emptyList(),
    val visibleProcesses: ImmutableListWrapper<ProcessItem> = ImmutableListWrapper(),
    val sidebarProcesses: ImmutableListWrapper<ProcessItem> = ImmutableListWrapper(),
    val androidAppCount: Int = 0,
    val allProcessesCount: Int = 0,
    val selectedUpid: Long? = null,
    val showProcessPickerSheet: Boolean = false,
    val processPickerQuery: String = "",
    val processPickerAppsOnly: Boolean = true,
    val presets: List<SqlPreset> = emptyList(),
    val timeDisplayMode: TimeDisplayMode = TimeDisplayMode.TRACE,
    val trackSidebarVisible: Boolean = true,
    val trackGutterVisible: Boolean = true,
    val hideEmptyTracks: Boolean = true,
    val jankOnlyFilter: Boolean = false,
    val pinMainThreads: Boolean = false,
    val selectedSlice: SliceDetailUi? = null,
    val areaSummaryText: String? = null,
    val detailsDrawerVisible: Boolean = false,
    val searchQuery: String = "",
    val searchResults: List<SearchHitUi> = emptyList(),
    val isSearchFocused: Boolean = false,
    val showCommandPalette: Boolean = false,
    val showCopyExportSheet: Boolean = false,
    val report: AnalysisReportUi = AnalysisReportUi(),
    val visibleBugs: ImmutableListWrapper<BugFindingUi> = ImmutableListWrapper(),
    val currentBugIndex: Int = -1,
    val isScanningBugs: Boolean = false,
    val severityFilter: String? = null,
    val categoryFilter: String? = null,
    val sqlText: String = "SELECT name, thread.name, DUR_MS(dur) AS dur_ms FROM slice LEFT JOIN thread USING(utid) ORDER BY dur DESC LIMIT 50;",
    val sqlResult: SqlResultUi = SqlResultUi(),
    val isRunningSql: Boolean = false,
    val pivotGroupBy: String = "slice",
    val pivotSortBy: String = "sum",
    val pivotRows: List<PivotRowUi> = emptyList(),
    val flameSource: String = "slice",
    val flamePivotQuery: String = "",
    val flameTotalValue: Double = 0.0,
    val flameUnit: String = "ms",
    val flameNodeCount: Int = 0,
    val flameTopHotspots: List<Pair<String, Double>> = emptyList(),
    val selectedProviderId: String = "gemini",
    val secondaryProviderId: String = "openai",
    val providerBaseUrl: String = "https://generativelanguage.googleapis.com/v1beta",
    val providerApiKey: String = "",
    val providerModelId: String = "gemini-2.5-pro",
    val modelSearchFilter: String = "",
    val discoveredModels: List<AiModelUi> = emptyList(),
    val isFetchingModels: Boolean = false,
    val tokenBudget: TokenBudgetOption = TokenBudgetOption.BALANCED_24K,
    val aiQuestion: String = "",
    val aiStreaming: Boolean = false,
    val aiActiveJobId: Long = -1L,
    val aiResponseText: String = "",
    val aiError: String? = null,
    val needsLocalNetworkPermission: Boolean = false,
    val statusMessage: String? = null,
    val isExporting: Boolean = false,
    val pendingExportRequest: PendingExportRequest? = null,
    val perfHud: PerfHudUi = PerfHudUi(),
) {
    val selectedProcess: ProcessItem?
        get() = selectedUpid?.let { id -> processes.firstOrNull { it.upid == id } }
}

@Immutable
data class PendingExportRequest(
    val format: ExportFormatSpec,
    val targetUpid: Long,
    val filename: String,
    val dataset: String = "bugs",
)

val BUILTIN_AI_PROVIDERS: List<AiProviderPreset> = listOf(
    AiProviderPreset(
        "gemini", "Google Gemini", "gemini_native",
        "https://generativelanguage.googleapis.com/v1beta", "gemini-2.5-pro",
        listOf("gemini-2.5-pro", "gemini-2.5-flash", "gemini-2.5-flash-lite"),
    ),
    AiProviderPreset(
        "openai", "OpenAI", "open_ai_compatible",
        "https://api.openai.com/v1", "gpt-5",
        listOf("gpt-5", "gpt-4.1", "o3", "o4-mini"),
    ),
    AiProviderPreset(
        "anthropic", "Anthropic Claude", "anthropic_native",
        "https://api.anthropic.com/v1", "claude-sonnet-4-5",
        listOf("claude-opus-4-5", "claude-sonnet-4-5", "claude-haiku-4-5"),
    ),
    AiProviderPreset(
        "openrouter", "OpenRouter (200+)", "open_ai_compatible",
        "https://openrouter.ai/api/v1", "deepseek/deepseek-r1",
        listOf("deepseek/deepseek-r1", "qwen/qwen3-coder", "google/gemini-2.5-flash", "anthropic/claude-sonnet-4.5"),
    ),
    AiProviderPreset(
        "deepseek", "DeepSeek", "open_ai_compatible",
        "https://api.deepseek.com/v1", "deepseek-reasoner",
        listOf("deepseek-reasoner", "deepseek-chat"),
    ),
    AiProviderPreset(
        "groq", "Groq", "open_ai_compatible",
        "https://api.groq.com/openai/v1", "llama-3.3-70b-versatile",
        listOf("llama-3.3-70b-versatile", "deepseek-r1-distill-llama-70b"),
    ),
    AiProviderPreset(
        "xai", "xAI Grok", "open_ai_compatible",
        "https://api.x.ai/v1", "grok-3",
        listOf("grok-3", "grok-3-mini"),
    ),
    AiProviderPreset(
        "mistral", "Mistral AI", "open_ai_compatible",
        "https://api.mistral.ai/v1", "mistral-large-latest",
        listOf("mistral-large-latest", "codestral-latest"),
    ),
    AiProviderPreset(
        "together", "Together AI", "open_ai_compatible",
        "https://api.together.xyz/v1", "meta-llama/Llama-3.3-70B-Instruct-Turbo",
        listOf("meta-llama/Llama-3.3-70B-Instruct-Turbo", "Qwen/Qwen2.5-Coder-32B-Instruct"),
    ),
    AiProviderPreset(
        "fireworks", "Fireworks AI", "open_ai_compatible",
        "https://api.fireworks.ai/inference/v1", "accounts/fireworks/models/deepseek-r1",
        listOf("accounts/fireworks/models/deepseek-r1"),
    ),
    AiProviderPreset(
        "perplexity", "Perplexity", "open_ai_compatible",
        "https://api.perplexity.ai", "sonar-pro",
        listOf("sonar-pro", "sonar-reasoning-pro"),
    ),
    AiProviderPreset(
        "local", "Local Ollama / llama.cpp", "open_ai_compatible",
        "http://127.0.0.1:11434/v1", "qwen2.5-coder:7b",
        listOf("qwen2.5-coder:7b", "llama3.1:8b", "deepseek-r1:8b"),
        isLocal = true,
    ),
)

private data class ViewportRequestSpec(
    val includeFlamegraph: Boolean,
    val overrideStartNs: Long? = null,
    val overrideEndNs: Long? = null,
    val forceReload: Boolean = false,
    val reuploadOnly: Boolean = false,
)

private data class BugFilterKey(
    val findings: List<BugFindingUi>,
    val severityFilter: String?,
    val categoryFilter: String?,
)

private data class ProcessFilterKey(
    val processes: List<ProcessItem>,
    val query: String,
    val appsOnly: Boolean,
)

class MainViewModel(
    private val cacheDirProvider: () -> File,
    private val contentResolver: ContentResolver,
    private val appPackageName: String,
    private val keyStore: SecureKeyStore,
    private val shouldRequestLocalNet: (String) -> Boolean,
    initialDisplayDensity: Float = 2.75f,
) : ViewModel() {

    private val cacheDirLazy: File by lazy(LazyThreadSafetyMode.SYNCHRONIZED) { cacheDirProvider() }

    private val _state = MutableStateFlow(MainUiState())
    val state: StateFlow<MainUiState> = _state.asStateFlow()

    // Load progress leaf flow isolated from MainUiState so trace loading never recomposes screens.
    private val _loadProgress = MutableStateFlow(LoadProgressUi())
    val loadProgress: StateFlow<LoadProgressUi> = _loadProgress.asStateFlow()

    // Clipboard writes are emitted to MainActivity so ClipboardManager runs strictly with an Activity UI Context.
    private val _copyEvents = MutableSharedFlow<Pair<String, String>>(extraBufferCapacity = 8)
    val copyEvents: SharedFlow<Pair<String, String>> = _copyEvents.asSharedFlow()

    // Strict single-flight conflated viewport pump: ONLY one sequential coroutine ever touches viewportBuffer.
    private val viewportSignalChannel = Channel<ViewportRequestSpec>(Channel.CONFLATED)
    private val viewportBufferMutex = Mutex()
    private val viewportWindowBounds = LongArray(6)
    private val maxViewportBufferBytes = 8 * 1024 * 1024 // Matches C++20 kMaxViewportBufferBytes (8 MiB)
    private var viewportBuffer: ByteBuffer =
        ByteBuffer.allocateDirect(4 * 1024 * 1024).order(ByteOrder.LITTLE_ENDIAN)
    private var lastUploadedHandle: Long = -1L
    private var lastUploadedUpid: Long? = null
    private var lastUploadedBytes: Int = 0
    private var lastUploadedIncludeFlame: Boolean = false
    private var lastViewportKey: LastViewportKey? = null
    private var lastFlameConfigKey: LastFlameConfigKey? = null
    private val viewportJsonBuilder = StringBuilder(256)
    private var activeTempImportFile: File? = null
    @Volatile
    private var viewportWidthPx: Float = 1080f
    @Volatile
    private var viewportHeightPx: Float = 1800f
    @Volatile
    private var displayDensity: Float = initialDisplayDensity.coerceIn(1f, 6f)

    private var loadPollJob: Job? = null
    private var viewportPumpJob: Job? = null
    private var bugScanJob: Job? = null
    private val aiBuffer = StringBuilder()
    @Volatile
    private var findingsByTs: List<BugFindingUi> = emptyList()
    @Volatile
    private var pendingExportBackup: PendingExportRequest? = null

    init {
        startViewportPump()
        startBackgroundFilterPipelines()
        // Wait for PTBugFinderApp's off-main preload so zero SharedPreferences/KeyStore/D-state
        // I/O ever touches Dispatchers.Main (PTB-0155, PTB-0075, PTB-0044, PTB-0065).
        viewModelScope.launch(PTBugFinderApp.boundedIoDispatcher) {
            PTBugFinderApp.keyStoreReady.await()
            val pageBytes = if (NativeRendererBridge.isLoaded) {
                NativeRendererBridge.nativeQueryRuntimePageSize()
            } else {
                0L
            }
            val savedProvider = keyStore.getCachedSetting("provider_id", "gemini")
            val preset = BUILTIN_AI_PROVIDERS.firstOrNull { it.id == savedProvider } ?: BUILTIN_AI_PROVIDERS.first()
            val baseUrl = keyStore.getCachedSetting("base_url_${preset.id}", preset.defaultBaseUrl)
            val modelId = keyStore.getCachedSetting("model_${preset.id}", preset.defaultModel)
            val apiKey = keyStore.getCachedSecret("api_key_${preset.id}")
            _state.update {
                it.copy(
                    runtimePageBytes = pageBytes,
                    selectedProviderId = preset.id,
                    providerBaseUrl = baseUrl,
                    providerModelId = modelId,
                    providerApiKey = apiKey,
                    needsLocalNetworkPermission = shouldRequestLocalNet(baseUrl),
                )
            }
        }
    }

    private fun startBackgroundFilterPipelines() {
        viewModelScope.launch(PTBugFinderApp.boundedComputeDispatcher) {
            _state
                .map { BugFilterKey(it.report.findings, it.severityFilter, it.categoryFilter) }
                .distinctUntilChanged()
                .collectLatest { key ->
                    val filtered = filterBugs(key.findings, key.severityFilter, key.categoryFilter)
                    _state.update { cur ->
                        if (cur.report.findings === key.findings &&
                            cur.severityFilter == key.severityFilter &&
                            cur.categoryFilter == key.categoryFilter
                        ) {
                            cur.copy(visibleBugs = ImmutableListWrapper(filtered))
                        } else {
                            cur
                        }
                    }
                }
        }
        viewModelScope.launch(PTBugFinderApp.boundedComputeDispatcher) {
            _state
                .map { ProcessFilterKey(it.processes, it.processPickerQuery, it.processPickerAppsOnly) }
                .distinctUntilChanged()
                .collectLatest { key ->
                    val appCount = key.processes.count { it.isAndroidApp }
                    val sidebar = if (key.appsOnly) {
                        key.processes.filter { it.isAndroidApp }
                    } else {
                        key.processes
                    }
                    val filtered = filterProcesses(key.processes, key.query, key.appsOnly)
                    _state.update { cur ->
                        if (cur.processes === key.processes &&
                            cur.processPickerQuery == key.query &&
                            cur.processPickerAppsOnly == key.appsOnly
                        ) {
                            cur.copy(
                                visibleProcesses = ImmutableListWrapper(filtered),
                                sidebarProcesses = ImmutableListWrapper(sidebar),
                                androidAppCount = appCount,
                                allProcessesCount = key.processes.size,
                            )
                        } else {
                            cur
                        }
                    }
                }
        }
    }

    private fun filterBugs(
        findings: List<BugFindingUi>,
        severityFilter: String?,
        categoryFilter: String?,
    ): List<BugFindingUi> {
        if (severityFilter == null && categoryFilter == null) return findings
        return findings.filter { f ->
            val sevOk = severityFilter == null || f.severity.equals(severityFilter, ignoreCase = true)
            val catOk = categoryFilter == null || f.category.contains(categoryFilter, ignoreCase = true)
            sevOk && catOk
        }
    }

    private fun filterProcesses(
        processes: List<ProcessItem>,
        query: String,
        appsOnly: Boolean,
    ): List<ProcessItem> {
        val needle = query.trim().lowercase(Locale.US)
        if (needle.isEmpty()) {
            return if (appsOnly) processes.filter { it.isAndroidApp } else processes
        }
        return processes.filter { proc ->
            if (appsOnly && !proc.isAndroidApp) return@filter false
            proc.searchKey.contains(needle)
        }
    }

    override fun onCleared() {
        super.onCleared()
        loadPollJob?.cancel()
        viewportPumpJob?.cancel()
        viewportSignalChannel.close()
        bugScanJob?.cancel()
        cleanupTempImportFile()
        val jobId = _state.value.aiActiveJobId
        if (jobId > 0 && NativeRustBridge.isLoaded) {
            NativeRustBridge.nativeCancelAiAnalysis(jobId)
        }
        val handle = _state.value.traceHandle
        if (handle > 0 && NativeRustBridge.isLoaded) {
            NativeRustBridge.nativeCloseTrace(handle)
        }
        if (NativeRendererBridge.isLoaded) {
            NativeRendererBridge.nativeSetInputLocked(false)
            NativeRendererBridge.nativeDestroy()
        }
    }

    fun restoreSavedTab(tab: AppTab) {
        _state.update { it.copy(activeTab = tab) }
    }

    fun selectTab(tab: AppTab) {
        _state.update {
            it.copy(
                activeTab = tab,
                isSearchFocused = if (tab == AppTab.TIMELINE) it.isSearchFocused else false,
            )
        }
        syncCanvasPausedAndInputLocked()
        if (NativeRendererBridge.isLoaded) {
            when (tab) {
                AppTab.TIMELINE -> {
                    NativeRendererBridge.nativeSetViewMode(NativeRendererBridge.VIEW_MODE_TIMELINE)
                    if (_state.value.traceHandle > 0) {
                        refreshViewportBuffer(includeFlamegraph = false, forceReload = false)
                    }
                }
                AppTab.FLAMEGRAPH -> {
                    NativeRendererBridge.nativeSetViewMode(NativeRendererBridge.VIEW_MODE_FLAMEGRAPH)
                    if (_state.value.traceHandle > 0) {
                        refreshFlamegraph()
                    }
                }
                AppTab.BUG_FINDER, AppTab.SQL_PIVOT, AppTab.AI_ASSISTANT -> Unit
            }
        }
    }

    fun clearStatusMessage() = _state.update { it.copy(statusMessage = null) }
    fun clearLoadError() = _state.update { it.copy(loadError = null) }
    fun setShowCommandPalette(show: Boolean) {
        _state.update { it.copy(showCommandPalette = show) }
        syncCanvasPausedAndInputLocked()
    }
    fun setShowCopyExportSheet(show: Boolean) {
        _state.update { it.copy(showCopyExportSheet = show) }
        syncCanvasPausedAndInputLocked()
    }
    fun toggleTrackSidebar() = _state.update { it.copy(trackSidebarVisible = !it.trackSidebarVisible) }
    fun toggleTrackGutter() {
        val next = !_state.value.trackGutterVisible
        _state.update { it.copy(trackGutterVisible = next) }
        if (NativeRendererBridge.isLoaded) {
            NativeRendererBridge.nativeSetTrackGutterVisible(next)
        }
    }
    fun toggleHideEmptyTracks() {
        val next = !_state.value.hideEmptyTracks
        _state.update { it.copy(hideEmptyTracks = next) }
        if (_state.value.traceHandle > 0L) {
            refreshViewportBuffer(
                includeFlamegraph = _state.value.activeTab == AppTab.FLAMEGRAPH,
                forceReload = true,
            )
        }
        postStatus(if (next) "Showing active tracks only" else "Showing all tracks")
    }
    fun toggleJankOnly() = _state.update { it.copy(jankOnlyFilter = !it.jankOnlyFilter) }
    fun togglePinMainThreads() {
        _state.update { it.copy(pinMainThreads = !it.pinMainThreads) }
        postStatus(if (_state.value.pinMainThreads) "Main threads pinned to top" else "Track order restored")
    }
    fun cycleTimeDisplayMode() {
        val modes = TimeDisplayMode.entries
        val next = modes[(_state.value.timeDisplayMode.ordinal + 1) % modes.size]
        _state.update { it.copy(timeDisplayMode = next) }
        postStatus("Clock mode: ${next.label}")
    }
    fun setSeverityFilter(sev: String?) = _state.update { it.copy(severityFilter = sev) }
    fun setCategoryFilter(cat: String?) = _state.update { it.copy(categoryFilter = cat) }
    fun setSqlText(text: String) = _state.update { it.copy(sqlText = text) }
    fun setPivotGroupBy(g: String) = _state.update { it.copy(pivotGroupBy = g) }
    fun setPivotSortBy(s: String) = _state.update { it.copy(pivotSortBy = s) }
    fun setFlameSource(src: String) {
        _state.update { it.copy(flameSource = src) }
        refreshFlamegraph()
    }
    fun setFlamePivotQuery(q: String) = _state.update { it.copy(flamePivotQuery = q) }
    fun setTokenBudget(b: TokenBudgetOption) = _state.update { it.copy(tokenBudget = b) }
    fun setAiQuestion(q: String) = _state.update { it.copy(aiQuestion = q) }
    fun setModelSearchFilter(f: String) = _state.update { it.copy(modelSearchFilter = f) }
    fun clearLocalNetworkBanner() = _state.update { it.copy(needsLocalNetworkPermission = false) }
    fun setPendingExportRequest(request: PendingExportRequest) {
        Log.i(
            UI_LOG_TAG,
            "PendingExportRequest saved: format=${request.format.wireName} targetUpid=${request.targetUpid} file=${request.filename} dataset=${request.dataset}",
        )
        pendingExportBackup = request
        _state.update { it.copy(pendingExportRequest = request) }
    }

    fun consumePendingExport(): PendingExportRequest {
        val current = _state.value.pendingExportRequest ?: pendingExportBackup
        pendingExportBackup = null
        _state.update { it.copy(pendingExportRequest = null) }
        if (current != null) {
            return current
        }
        val fallbackUpid = _state.value.selectedUpid ?: -1L
        val fallbackSpec = ExportFormatSpec.SELECTED_APP_BUGS_TXT
        val fallback = PendingExportRequest(
            format = fallbackSpec,
            targetUpid = fallbackUpid,
            filename = suggestedExportFileName(fallbackSpec),
            dataset = "bugs",
        )
        Log.w(
            UI_LOG_TAG,
            "consumePendingExport() was null after SAF return; defaulting to ${fallback.format.wireName} targetUpid=${fallback.targetUpid}",
        )
        return fallback
    }

    fun setSearchFocused(focused: Boolean) {
        if (_state.value.isSearchFocused == focused) return
        _state.update { it.copy(isSearchFocused = focused) }
        syncCanvasPausedAndInputLocked()
    }

    fun setShowProcessPickerSheet(show: Boolean) {
        _state.update {
            it.copy(
                showProcessPickerSheet = show,
                processPickerQuery = if (show) it.processPickerQuery else "",
            )
        }
        syncCanvasPausedAndInputLocked()
    }

    private fun syncCanvasPausedAndInputLocked() {
        val st = _state.value
        val overlayOpen = st.showProcessPickerSheet || st.showCopyExportSheet || st.showCommandPalette
        val isCanvasTab = st.activeTab == AppTab.TIMELINE || st.activeTab == AppTab.FLAMEGRAPH
        val locked = st.isSearchFocused || overlayOpen
        val paused = !isCanvasTab || overlayOpen
        if (NativeRendererBridge.isLoaded) {
            NativeRendererBridge.nativeSetInputLocked(locked)
            NativeRendererBridge.nativeSetRenderPaused(paused)
        }
    }

    fun setProcessPickerQuery(query: String) = _state.update { it.copy(processPickerQuery = query) }
    fun setProcessPickerAppsOnly(appsOnly: Boolean) = _state.update { it.copy(processPickerAppsOnly = appsOnly) }

    fun selectTargetProcess(upid: Long?) {
        val normalized = upid?.takeIf { it > 0L }
        val targetProc = normalized?.let { id -> _state.value.processes.firstOrNull { it.upid == id } }
        _state.update {
            it.copy(
                selectedUpid = normalized,
                showProcessPickerSheet = false,
                processPickerQuery = "",
                selectedSlice = null,
                areaSummaryText = null,
                detailsDrawerVisible = false,
            )
        }
        syncCanvasPausedAndInputLocked()
        if (_state.value.traceHandle > 0) {
            val summary = _state.value.summary
            val traceMin = summary?.startTsNs ?: 0L
            val traceMax = (summary?.endTsNs ?: 0L).coerceAtLeast(traceMin + 1_000_000L)
            val procMin = targetProc?.effectiveMinNs ?: 0L
            val procMax = targetProc?.effectiveMaxNs ?: 0L
            val hasProcBounds = procMin > 0L && procMax > procMin
            val focusStart = if (hasProcBounds) procMin else traceMin
            val focusEnd = if (hasProcBounds) {
                procMax.coerceAtLeast(focusStart + 1_000_000L)
            } else {
                traceMax
            }

            if (NativeRendererBridge.isLoaded) {
                // Reset scrollY = 0f and immediately frame the selected app's active window.
                NativeRendererBridge.nativeResetViewport()
                NativeRendererBridge.nativeFocusRange(focusStart, focusEnd, -1L)
            }
            runBugScan()
            refreshViewportBuffer(
                includeFlamegraph = _state.value.activeTab == AppTab.FLAMEGRAPH,
                overrideStartNs = focusStart,
                overrideEndNs = focusEnd,
                forceReload = true,
            )
        }
    }

    fun openTraceUri(uri: Uri) {
        if (!NativeRustBridge.isLoaded) {
            _state.update {
                it.copy(
                    isLoadingTrace = false,
                    loadError = "Rust trace engine (libptbugfinder_rust.so) is not bundled in this build.",
                )
            }
            return
        }
        loadPollJob?.cancel()
        bugScanJob?.cancel()

        _loadProgress.value = LoadProgressUi(
            stageLabel = "Opening trace file…",
            formatLabel = "",
            fraction = 0.02f,
        )
        _state.update {
            it.copy(
                isLoadingTrace = true,
                loadError = null,
                selectedSlice = null,
                areaSummaryText = null,
                detailsDrawerVisible = false,
                currentBugIndex = -1,
                activeTab = AppTab.TIMELINE,
            )
        }
        if (NativeRendererBridge.isLoaded) {
            NativeRendererBridge.nativeSetViewMode(NativeRendererBridge.VIEW_MODE_TIMELINE)
            NativeRendererBridge.nativeSetRenderPaused(false)
        }

        viewModelScope.launch {
            val openResult = withContext(PTBugFinderApp.boundedIoDispatcher) {
                PTBugFinderApp.rustInitReady.await()
                openTraceFromUriOnIo(uri)
            }
            val handle = openResult.first
            val errorMsg = openResult.second
            if (handle <= 0L) {
                _loadProgress.value = LoadProgressUi()
                _state.update {
                    it.copy(
                        isLoadingTrace = false,
                        loadError = errorMsg ?: "Could not open trace file (error $handle).",
                    )
                }
                return@launch
            }

            val prev = _state.value.traceHandle
            if (prev > 0L && prev != handle) {
                withContext(PTBugFinderApp.boundedIoDispatcher) {
                    NativeRustBridge.nativeCloseTrace(prev)
                }
            }
            viewportBufferMutex.withLock {
                lastUploadedHandle = -1L
                lastUploadedUpid = null
                lastUploadedBytes = 0
                lastUploadedIncludeFlame = false
                lastViewportKey = null
            }
            lastFlameConfigKey = null
            _loadProgress.value = LoadProgressUi(
                stageLabel = "Detecting trace format…",
                formatLabel = "",
                fraction = 0.05f,
            )
            findingsByTs = emptyList()
            _state.update {
                it.copy(
                    traceHandle = handle,
                    isLoadingTrace = true,
                    loadError = null,
                    summary = null,
                    processes = emptyList(),
                    visibleProcesses = ImmutableListWrapper(),
                    sidebarProcesses = ImmutableListWrapper(),
                    androidAppCount = 0,
                    allProcessesCount = 0,
                    selectedUpid = null,
                    processPickerAppsOnly = true,
                    processPickerQuery = "",
                    report = AnalysisReportUi(),
                    visibleBugs = ImmutableListWrapper(),
                    currentBugIndex = -1,
                )
            }
            pollTraceLoad(handle)
        }
    }

    /**
     * Safely opens a SAF/content/file URI with zero leaked Cursor/ParcelFileDescriptor/InputStream:
     * 1. Queries DISPLAY_NAME with `.use { }`.
     * 2. Tries `openFileDescriptor(uri, "r")`; detaches FD strictly when handing ownership to Rust,
     *    closing `pfd` in `finally` if anything fails before detach.
     * 3. Falls back to `openInputStream(uri)?.use { }` streaming into a cache temp file passed to
     *    `nativeOpenTracePath` for virtual document providers (Drive, email attachments, etc.).
     */
    private fun openTraceFromUriOnIo(uri: Uri): Pair<Long, String?> {
        val displayName = resolveDisplayNameOnIo(uri) ?: "trace.perfetto-trace"
        var lastError: String? = null

        var pfd: ParcelFileDescriptor? = try {
            contentResolver.openFileDescriptor(uri, "r")
        } catch (e: Exception) {
            lastError = "openFileDescriptor failed: ${e.message ?: e::class.java.simpleName}"
            null
        }

        if (pfd != null) {
            val fdHandle = try {
                val detachedFd = pfd.detachFd()
                NativeRustBridge.nativeOpenTraceFd(detachedFd, displayName)
            } catch (e: Exception) {
                lastError = "Trace FD ingestion failed: ${e.message ?: e::class.java.simpleName}"
                -1L
            } finally {
                // Safe whether detachFd() succeeded or threw: guarantees CloseGuard release.
                runCatching { pfd.close() }
            }
            if (fdHandle > 0L) {
                cleanupTempImportFile()
                return fdHandle to null
            }
            return fdHandle to (lastError ?: "Native FD open returned code $fdHandle")
        }

        // Virtual provider fallback strictly when openFileDescriptor returned null.
        val importsDir = File(cacheDirLazy, "imports").apply { mkdirs() }
        val safeName = displayName.replace(Regex("[^A-Za-z0-9._-]"), "_").take(80).ifEmpty { "trace.bin" }
        val tempFile = File(importsDir, "import_${System.currentTimeMillis()}_$safeName")
        return try {
            val stream = contentResolver.openInputStream(uri)
                ?: return -1L to (lastError ?: "Document provider returned null stream for $displayName")
            stream.use { input ->
                FileOutputStream(tempFile).use { output ->
                    input.copyTo(output, bufferSize = 64 * 1024)
                    output.flush()
                }
            }
            if (tempFile.length() <= 0L) {
                tempFile.delete()
                return -1L to "Selected trace file is empty (0 bytes)."
            }
            val pathHandle = NativeRustBridge.nativeOpenTracePath(tempFile.absolutePath, displayName)
            if (pathHandle > 0L) {
                cleanupTempImportFile()
                activeTempImportFile = tempFile
                pathHandle to null
            } else {
                tempFile.delete()
                pathHandle to "Could not open trace path (error $pathHandle)."
            }
        } catch (e: Exception) {
            tempFile.delete()
            -1L to (lastError ?: "Failed reading stream: ${e.message ?: e::class.java.simpleName}")
        }
    }

    private fun cleanupTempImportFile() {
        val old = activeTempImportFile
        activeTempImportFile = null
        if (old != null) {
            runCatching { old.delete() }
        }
    }

    private fun pollTraceLoad(handle: Long) {
        loadPollJob?.cancel()
        loadPollJob = viewModelScope.launch(PTBugFinderApp.boundedComputeDispatcher) {
            var badJsonCount = 0
            var lastLabel = ""
            var lastFormat = ""
            var lastFraction = -1f
            while (true) {
                val raw = NativeRustBridge.nativeGetLoadProgress(handle)
                val obj = runCatching { JSONObject(raw) }.getOrNull()
                if (obj == null) {
                    badJsonCount++
                    if (badJsonCount >= 12) {
                        _state.update {
                            it.copy(
                                isLoadingTrace = false,
                                loadError = "Trace loader returned invalid progress response: ${raw.take(180)}",
                            )
                        }
                        break
                    }
                    delay(250L)
                    continue
                }
                badJsonCount = 0

                val stateStr = obj.optString("state", "")
                val stage = obj.optInt("stage", 0)
                val stageName = obj.optString("stage_name", "")
                val fmt = obj.optString("format", "").takeIf { it.isNotEmpty() && it != "null" }.orEmpty()
                val slices = obj.optLong("slices", obj.optLong("slices_ingested", 0L))
                val total = obj.optLong("total_bytes", 0L)
                val read = obj.optLong("bytes_read", 0L)
                val percent = if (obj.has("percent")) {
                    obj.optInt("percent", 0).coerceIn(0, 100)
                } else if (total > 0L) {
                    ((read.toDouble() / total.toDouble()) * 100.0).toInt().coerceIn(0, 99)
                } else {
                    0
                }
                val err = obj.optString("error").takeIf { it.isNotEmpty() && it != "null" }
                val progressMinNs = obj.optLong("minNs", 0L)
                val progressMaxNs = obj.optLong("maxNs", 0L)

                val isReady = stateStr.equals("READY", ignoreCase = true) || stage == 6
                val isError = stateStr.equals("ERROR", ignoreCase = true) || stage == 7

                val baseLabel = when (stageName) {
                    "detect" -> "Detecting format"
                    "decompress" -> "Decompressing stream"
                    "ingest" -> "Streaming & indexing slices"
                    "index" -> "Building R-Tree & FTS5 indexes"
                    "analyze" -> "Scanning bugs & improvements"
                    "ready" -> "Ready"
                    "error" -> "Failed"
                    else -> when (stage) {
                        1 -> "Detecting format"
                        2 -> "Decompressing stream"
                        3 -> "Streaming & indexing slices"
                        4 -> "Building R-Tree & FTS5 indexes"
                        5 -> "Scanning bugs & improvements"
                        6 -> "Ready"
                        7 -> "Failed"
                        else -> "Loading"
                    }
                }
                val fmtSuffix = if (fmt.isNotEmpty()) " ($fmt)" else ""
                val sliceSuffix = if (slices > 0L) " · $slices slices" else ""
                val label = if (isReady) {
                    "Ready$fmtSuffix$sliceSuffix"
                } else if (isError) {
                    "Failed"
                } else {
                    "$baseLabel$fmtSuffix$sliceSuffix · $percent%"
                }
                val frac = if (isReady) 1f else (percent / 100f).coerceIn(0.02f, 0.99f)

                if (label != lastLabel || fmt != lastFormat || frac != lastFraction) {
                    lastLabel = label
                    lastFormat = fmt
                    lastFraction = frac
                    _loadProgress.value = LoadProgressUi(
                        stageLabel = label,
                        formatLabel = fmt,
                        fraction = frac,
                    )
                }

                if (isReady) {
                    loadOverviewAndDisplay(handle, progressMinNs, progressMaxNs)
                    break
                }
                if (isError) {
                    _loadProgress.value = LoadProgressUi()
                    _state.update {
                        it.copy(
                            isLoadingTrace = false,
                            loadError = err ?: "Failed to parse trace file.",
                        )
                    }
                    break
                }
                delay(250L)
            }
        }
    }

    private suspend fun loadOverviewAndDisplay(handle: Long, fallbackMinNs: Long, fallbackMaxNs: Long) {
        val overviewRaw = NativeRustBridge.nativeGetTraceOverview(handle)
        val obj = runCatching { JSONObject(overviewRaw) }.getOrNull()
        if (obj == null || obj.has("error")) {
            val err = obj?.optString("error")?.takeIf { it.isNotEmpty() && it != "null" }
                ?: "Failed to read trace overview."
            _state.update { it.copy(isLoadingTrace = false, loadError = err) }
            return
        }

        val summaryObj = obj.optJSONObject("summary")
        val summary = if (summaryObj != null) {
            val rawStart = summaryObj.optLong("start_ts_ns", fallbackMinNs)
            val rawEnd = summaryObj.optLong("end_ts_ns", fallbackMaxNs)
            val minNs = if (rawEnd > rawStart) rawStart else fallbackMinNs
            val maxNs = if (rawEnd > rawStart) rawEnd else fallbackMaxNs
            TraceSummaryUi(
                displayName = obj.optString("display_name", "trace"),
                format = summaryObj.optString("format", ""),
                fileSizeBytes = summaryObj.optLong("file_size_bytes"),
                startTsNs = minNs,
                endTsNs = maxNs,
                durationMs = summaryObj.optDouble("duration_ms"),
                processCount = summaryObj.optLong("process_count"),
                threadCount = summaryObj.optLong("thread_count"),
                trackCount = summaryObj.optLong("track_count"),
                sliceCount = summaryObj.optLong("slice_count"),
                schedCount = summaryObj.optLong("sched_count"),
                counterCount = summaryObj.optLong("counter_count"),
                logCount = summaryObj.optLong("log_count"),
                frameCount = summaryObj.optLong("frame_count"),
                binderCount = summaryObj.optLong("binder_count"),
                heapObjectCount = summaryObj.optLong("heap_object_count"),
                callstackCount = summaryObj.optLong("callstack_sample_count"),
                packetsLost = summaryObj.optLong("packets_lost"),
            )
        } else {
            null
        }

        val procs = buildList {
            val arr = obj.optJSONArray("processes")
            if (arr != null) {
                for (i in 0 until arr.length()) {
                    val p = arr.optJSONObject(i) ?: continue
                    val pkg = p.optString("packageName", p.optString("package_name", "")).trim()
                    val procName = p.optString("processName", p.optString("process_name", p.optString("name", ""))).trim()
                    val label = p.optString("displayLabel", p.optString("display_label", "")).trim()
                    val isApp = if (p.has("isAndroidApp")) {
                        p.optBoolean("isAndroidApp", false)
                    } else {
                        p.optBoolean("is_android_app", false)
                    }
                    val isDebug = if (p.has("isDebuggable")) {
                        p.optBoolean("isDebuggable", false)
                    } else {
                        p.optBoolean("is_debuggable", false)
                    }
                    val sliceCount = if (p.has("sliceCount")) {
                        p.optLong("sliceCount", 0L)
                    } else {
                        p.optLong("slice_count", 0L)
                    }
                    val frameCount = if (p.has("frameCount")) {
                        p.optLong("frameCount", 0L)
                    } else {
                        p.optLong("frame_count", 0L)
                    }
                    val threadCount = if (p.has("threadCount")) {
                        p.optLong("threadCount", 0L)
                    } else {
                        p.optLong("thread_count", 0L)
                    }
                    val bugCount = if (p.has("bugCount")) {
                        p.optInt("bugCount", 0)
                    } else {
                        p.optInt("bug_count", 0)
                    }
                    val minTs = p.optLong("min_ts", p.optLong("minTs", 0L))
                    val maxTs = p.optLong("max_ts", p.optLong("maxTs", 0L))
                    val appMinNs = p.optLong("appMinNs", p.optLong("app_min_ns", minTs))
                    val appMaxNs = p.optLong("appMaxNs", p.optLong("app_max_ns", maxTs))
                    val rustStats = p.optString("formattedStats", "").trim()
                    val formattedStats = if (rustStats.isNotEmpty()) {
                        rustStats
                    } else {
                        buildString {
                            append("PID ").append(p.optInt("pid"))
                            if (p.optInt("uid", 0) > 0) append(" · UID ").append(p.optInt("uid", 0))
                            if (isApp) append(" · APP")
                            if (isDebug) append(" · DEBUGGABLE")
                            append(" · ").append(sliceCount).append(" slices · ").append(frameCount).append(" frames · ").append(threadCount).append(" threads")
                            if (bugCount > 0) append(" · ").append(bugCount).append(" bugs")
                        }
                    }
                    val compactStats = buildString {
                        append("PID ").append(p.optInt("pid")).append(" · ").append(sliceCount).append("s · ").append(frameCount).append('f')
                        if (isDebug) append(" · DBG")
                    }
                    val pidInt = p.optInt("pid")
                    val uidInt = p.optInt("uid", 0)
                    val searchKey = buildString(pkg.length + label.length + procName.length + 24) {
                        append(pkg.lowercase(Locale.US)).append(' ')
                        append(label.lowercase(Locale.US)).append(' ')
                        append(procName.lowercase(Locale.US)).append(' ')
                        append(pidInt).append(' ')
                        append(uidInt)
                    }
                    add(
                        ProcessItem(
                            upid = p.optLong("upid"),
                            pid = pidInt,
                            uid = uidInt,
                            packageName = pkg,
                            processName = procName,
                            displayLabel = label,
                            isAndroidApp = isApp,
                            isDebuggable = isDebug,
                            sliceCount = sliceCount,
                            frameCount = frameCount,
                            threadCount = threadCount,
                            bugCount = bugCount,
                            minTsNs = minTs,
                            maxTsNs = maxTs,
                            appMinNs = appMinNs,
                            appMaxNs = appMaxNs,
                            formattedStats = formattedStats,
                            compactStats = compactStats,
                            searchKey = searchKey,
                        )
                    )
                }
            }
        }.sortedWith(
            compareByDescending<ProcessItem> { it.isAndroidApp }
                .thenByDescending { it.frameCount * 50L + it.sliceCount + it.threadCount }
                .thenBy { it.primaryLabel.lowercase(Locale.US) }
        )

        val presets = buildList {
            val arr = obj.optJSONArray("presets")
            if (arr != null) {
                for (i in 0 until arr.length()) {
                    val pr = arr.optJSONObject(i) ?: continue
                    add(SqlPreset(pr.optString("id"), pr.optString("label")))
                }
            }
        }

        // Auto-select the highest-activity user Android app, or All Processes (null) if none exist.
        val bestAndroidApp = procs.firstOrNull { it.isAndroidApp }
        val autoUpid = bestAndroidApp?.upid
        val hasAnyAndroidApp = bestAndroidApp != null
        val appCount = procs.count { it.isAndroidApp }
        val initialFilteredProcs = if (hasAnyAndroidApp) procs.filter { it.isAndroidApp } else procs

        _state.update {
            it.copy(
                isLoadingTrace = false,
                loadError = null,
                summary = summary,
                processes = procs,
                visibleProcesses = ImmutableListWrapper(initialFilteredProcs),
                sidebarProcesses = ImmutableListWrapper(initialFilteredProcs),
                androidAppCount = appCount,
                allProcessesCount = procs.size,
                selectedUpid = autoUpid,
                processPickerAppsOnly = hasAnyAndroidApp,
                presets = presets,
                statusMessage = "Loaded ${summary?.displayName ?: "trace"} (${summary?.sliceCount ?: 0} slices)",
            )
        }

        val traceMin = summary?.startTsNs ?: fallbackMinNs
        val traceMax = (summary?.endTsNs ?: fallbackMaxNs).coerceAtLeast(traceMin + 1_000_000L)
        val appMin = bestAndroidApp?.effectiveMinNs ?: 0L
        val appMax = bestAndroidApp?.effectiveMaxNs ?: 0L
        val minNs = if (appMin > 0L && appMax > appMin) appMin else traceMin
        val maxNs = if (appMin > 0L && appMax > appMin) appMax.coerceAtLeast(minNs + 1_000_000L) else traceMax
        if (NativeRendererBridge.isLoaded) {
            NativeRendererBridge.nativeSetViewMode(NativeRendererBridge.VIEW_MODE_TIMELINE)
            NativeRendererBridge.nativeSetRenderPaused(false)
            NativeRendererBridge.nativeResetViewport()
            NativeRendererBridge.nativeFocusRange(minNs, maxNs, -1L)
        }

        // Enqueue single-flight initial viewport population + parallel bug scan on Dispatchers.Default.
        refreshViewportBuffer(
            includeFlamegraph = false,
            overrideStartNs = minNs,
            overrideEndNs = maxNs,
            forceReload = true,
        )
        runBugScan()
    }

    fun runBugScan() {
        val st = _state.value
        if (st.traceHandle <= 0L || !NativeRustBridge.isLoaded) return
        bugScanJob?.cancel()
        bugScanJob = viewModelScope.launch(PTBugFinderApp.boundedComputeDispatcher) {
            _state.update { it.copy(isScanningBugs = true) }
            val raw = NativeRustBridge.nativeRunBugScan(
                st.traceHandle,
                st.selectedUpid ?: 0L,
                0L,
                0L,
            )
            val parsed = parseAnalysisReport(raw)
            findingsByTs = parsed.findings.sortedBy { it.tsNs }
            _state.update { cur ->
                val filtered = filterBugs(parsed.findings, cur.severityFilter, cur.categoryFilter)
                cur.copy(
                    report = parsed,
                    visibleBugs = ImmutableListWrapper(filtered),
                    isScanningBugs = false,
                    currentBugIndex = -1,
                )
            }
        }
    }

    private fun startViewportPump() {
        viewportPumpJob?.cancel()
        viewportPumpJob = viewModelScope.launch(PTBugFinderApp.boundedComputeDispatcher) {
            for (spec in viewportSignalChannel) {
                processViewportRequest(spec)
            }
        }
    }

    private suspend fun processViewportRequest(spec: ViewportRequestSpec) {
        viewportBufferMutex.withLock {
            val st = _state.value
            val handle = st.traceHandle
            val summary = st.summary ?: return
            if (handle <= 0L || !NativeRustBridge.isLoaded || !NativeRendererBridge.isLoaded) return

            val upid = st.selectedUpid?.takeIf { it > 0L }
            val cacheMatches = lastUploadedHandle == handle &&
                lastUploadedUpid == upid &&
                lastUploadedIncludeFlame == spec.includeFlamegraph &&
                lastUploadedBytes > 0

            if (spec.reuploadOnly) {
                // Never trigger a fresh Rust viewport/flamegraph query from surfaceChanged/WindowInsets.
                if (cacheMatches) {
                    viewportBuffer.position(0)
                    viewportBuffer.limit(lastUploadedBytes)
                    NativeRendererBridge.nativeUploadViewportBuffer(viewportBuffer, lastUploadedBytes)
                }
                return
            }

            if (!spec.forceReload && cacheMatches && !NativeRendererBridge.nativeNeedsViewportRefresh()) {
                return
            }

            // Always query live C++20 viewport bounds (startNs, endNs, scrollY, areaSelection, needsRefresh).
            NativeRendererBridge.nativeGetViewportWindow(viewportWindowBounds)
            val rawScrollY = java.lang.Float.intBitsToFloat(viewportWindowBounds[2].toInt())
            val liveScrollY = if (rawScrollY.isFinite() && rawScrollY >= 0f) rawScrollY else 0f

            val traceStart = summary.startTsNs
            val traceEnd = summary.endTsNs.coerceAtLeast(traceStart + 1_000_000L)
            val hasOverride = spec.overrideStartNs != null && spec.overrideEndNs != null && spec.overrideEndNs > spec.overrideStartNs
            val hasNativeRange = viewportWindowBounds[1] > viewportWindowBounds[0]

            val baseStart = when {
                hasOverride -> spec.overrideStartNs
                hasNativeRange -> viewportWindowBounds[0]
                else -> traceStart
            }
            val baseEnd = when {
                hasOverride -> spec.overrideEndNs
                hasNativeRange -> viewportWindowBounds[1]
                else -> traceEnd
            }

            // 2.5x horizontal overscan window (+75% each side) clamped to real trace bounds.
            val baseSpan = (baseEnd.toDouble() - baseStart.toDouble()).coerceAtLeast(1_000_000.0)
            val halfPad = baseSpan * 0.75
            val t0 = (baseStart.toDouble() - halfPad).coerceAtLeast(traceStart.toDouble()).toLong()
            val t1 = (baseEnd.toDouble() + halfPad).coerceAtMost(traceEnd.toDouble()).toLong().coerceAtLeast(t0 + 1_000_000L)

            val scrollYBucket = (liveScrollY / 16f).toInt()
            val flameMetric = if (spec.includeFlamegraph) st.flameSource else ""
            val flameQuery = if (spec.includeFlamegraph) st.flamePivotQuery.trim() else ""
            val hideEmpty = st.hideEmptyTracks
            val newKey = LastViewportKey(
                handle = handle,
                includeFlame = spec.includeFlamegraph,
                hideEmptyTracks = hideEmpty,
                targetUpid = upid,
                fetchStartNs = t0,
                fetchEndNs = t1,
                scrollYBucket = scrollYBucket,
                flameMetric = flameMetric,
                flameQuery = flameQuery,
            )

            if (!spec.forceReload && lastUploadedBytes > 0 && newKey == lastViewportKey) {
                return
            }

            val canonicalTrackHeightPx = 36f * displayDensity
            viewportJsonBuilder.setLength(0)
            viewportJsonBuilder.append("{\"ts_start_ns\":").append(t0)
                .append(",\"ts_end_ns\":").append(t1)
                .append(",\"max_slices\":15000")
                .append(",\"include_flamegraph\":").append(spec.includeFlamegraph)
                .append(",\"hideEmptyTracks\":").append(hideEmpty)
                .append(",\"scroll_y\":").append(liveScrollY)
                .append(",\"viewport_height_px\":").append(viewportHeightPx.coerceAtLeast(240f))
                .append(",\"track_height_px\":").append(canonicalTrackHeightPx)
            if (upid != null) {
                viewportJsonBuilder.append(",\"target_upid\":").append(upid)
            }
            viewportJsonBuilder.append('}')
            val req = viewportJsonBuilder.toString()

            viewportBuffer.clear()
            var written = NativeRustBridge.nativePopulateViewportBuffer(handle, req, viewportBuffer)
            if (written < -1024) {
                val needed = (-written).coerceAtMost(maxViewportBufferBytes)
                if (needed > viewportBuffer.capacity()) {
                    viewportBuffer = ByteBuffer.allocateDirect(needed).order(ByteOrder.LITTLE_ENDIAN)
                    viewportBuffer.clear()
                    written = NativeRustBridge.nativePopulateViewportBuffer(handle, req, viewportBuffer)
                }
            }
            if (written == 0) {
                // Rust confirmed identical viewport payload: skip redundant upload/staging completely.
                lastViewportKey = newKey
                return
            }
            if (written > 0 && written <= viewportBuffer.capacity()) {
                viewportBuffer.position(0)
                viewportBuffer.limit(written)
                val ok = NativeRendererBridge.nativeUploadViewportBuffer(viewportBuffer, written)
                if (ok) {
                    lastUploadedHandle = handle
                    lastUploadedUpid = upid
                    lastUploadedBytes = written
                    lastUploadedIncludeFlame = spec.includeFlamegraph
                    lastViewportKey = newKey
                } else {
                    lastViewportKey = null
                }
            }
        }
    }

    private data class LastViewportKey(
        val handle: Long,
        val includeFlame: Boolean,
        val hideEmptyTracks: Boolean,
        val targetUpid: Long?,
        val fetchStartNs: Long,
        val fetchEndNs: Long,
        val scrollYBucket: Int,
        val flameMetric: String,
        val flameQuery: String,
    )

    private data class LastFlameConfigKey(
        val handle: Long,
        val targetUpid: Long?,
        val source: String,
        val query: String,
    )

    /** Called by VulkanTimelineSurfaceView only when C++20 nativeNeedsViewportRefresh() returns true. */
    fun onViewportGestureMoved() {
        val st = _state.value
        if (st.traceHandle <= 0L || !NativeRendererBridge.isLoaded) return
        if (NativeRendererBridge.nativeNeedsViewportRefresh()) {
            viewportSignalChannel.trySend(
                ViewportRequestSpec(
                    includeFlamegraph = st.activeTab == AppTab.FLAMEGRAPH,
                    forceReload = false,
                )
            )
        }
    }

    /**
     * Re-submits the cached viewport buffer through the single-flight conflated pump when
     * `VulkanTimelineSurfaceView` attaches (e.g., returning from SAF picker or tab switch).
     */
    fun resubmitCurrentViewport() {
        val st = _state.value
        if (st.traceHandle <= 0L || !NativeRendererBridge.isLoaded) return

        val wantFlame = st.activeTab == AppTab.FLAMEGRAPH
        val mode = if (wantFlame) {
            NativeRendererBridge.VIEW_MODE_FLAMEGRAPH
        } else {
            NativeRendererBridge.VIEW_MODE_TIMELINE
        }
        NativeRendererBridge.nativeSetViewMode(mode)

        viewportSignalChannel.trySend(
            ViewportRequestSpec(
                includeFlamegraph = wantFlame,
                forceReload = false,
                reuploadOnly = true,
            )
        )
    }

    fun updateViewportSizePx(widthPx: Float, heightPx: Float) {
        val validW = widthPx > 1f && widthPx.isFinite()
        val validH = heightPx > 1f && heightPx.isFinite()
        if (!validW && !validH) return
        val dW = if (validW) kotlin.math.abs(widthPx - viewportWidthPx) else 0f
        val dH = if (validH) kotlin.math.abs(heightPx - viewportHeightPx) else 0f
        if (dW < 4f && dH < 4f) return
        if (validW) viewportWidthPx = widthPx
        if (validH) viewportHeightPx = heightPx
    }

    fun dismissDetailsDrawer() {
        _state.update {
            it.copy(
                selectedSlice = null,
                areaSummaryText = null,
                detailsDrawerVisible = false,
            )
        }
        if (NativeRendererBridge.isLoaded) {
            // Clear native selection highlight cleanly via out-of-bounds hit test.
            NativeRendererBridge.nativeHitTest(-1f, -1f)
        }
    }

    fun clearSelection() = dismissDetailsDrawer()

    fun zoomIn() {
        if (!NativeRendererBridge.isLoaded || _state.value.summary == null) return
        NativeRendererBridge.nativeZoomByFactor(1.6f)
        onViewportGestureMoved()
    }

    fun zoomOut() {
        if (!NativeRendererBridge.isLoaded || _state.value.summary == null) return
        NativeRendererBridge.nativeZoomByFactor(0.625f)
        onViewportGestureMoved()
    }

    fun resetZoomFitAll() {
        val summary = _state.value.summary ?: return
        val minNs = summary.startTsNs
        val maxNs = summary.endTsNs.coerceAtLeast(minNs + 1_000_000L)
        if (NativeRendererBridge.isLoaded) {
            NativeRendererBridge.nativeSetViewMode(NativeRendererBridge.VIEW_MODE_TIMELINE)
            NativeRendererBridge.nativeSetRenderPaused(false)
            NativeRendererBridge.nativeResetViewport()
        }
        refreshViewportBuffer(
            includeFlamegraph = false,
            overrideStartNs = minNs,
            overrideEndNs = maxNs,
            forceReload = true,
        )
    }

    fun jumpNextBug() {
        stepBugFinding(delta = 1)
    }

    fun jumpPrevBug() {
        stepBugFinding(delta = -1)
    }

    private fun stepBugFinding(delta: Int) {
        val sorted = findingsByTs.ifEmpty { _state.value.report.findings }
        if (sorted.isEmpty()) {
            postStatus("No bug findings in current selection")
            return
        }
        val cur = _state.value.currentBugIndex
        val next = when {
            cur < 0 -> if (delta >= 0) 0 else sorted.lastIndex
            else -> (cur + delta + sorted.size) % sorted.size
        }
        val bug = sorted[next]
        _state.update { it.copy(currentBugIndex = next) }
        jumpToTimeline(bug.tsNs, bug.durNs, bug.sliceId)
        postStatus("Bug ${next + 1}/${sorted.size}: ${bug.title}")
    }

    fun refreshViewportBuffer(
        includeFlamegraph: Boolean,
        overrideStartNs: Long? = null,
        overrideEndNs: Long? = null,
        forceReload: Boolean = true,
    ) {
        if (_state.value.traceHandle <= 0L || !NativeRustBridge.isLoaded || !NativeRendererBridge.isLoaded) return
        viewportSignalChannel.trySend(
            ViewportRequestSpec(
                includeFlamegraph = includeFlamegraph,
                overrideStartNs = overrideStartNs,
                overrideEndNs = overrideEndNs,
                forceReload = forceReload,
                reuploadOnly = false,
            )
        )
    }

    fun onVulkanHitTest(xPx: Float, yPx: Float) {
        if (!NativeRendererBridge.isLoaded) return
        val hit = NativeRendererBridge.nativeHitTest(xPx, yPx)
        if (hit == null || hit.size < 4) {
            dismissDetailsDrawer()
            return
        }
        val itemType = hit[0].toInt()
        val itemId = hit[1]
        if (itemType == 1 && itemId > 0L && _state.value.traceHandle > 0L) {
            loadSliceDetails(itemId)
        } else if (itemType == 0) {
            dismissDetailsDrawer()
        }
    }

    fun loadSliceDetails(sliceId: Long) {
        val handle = _state.value.traceHandle
        if (handle <= 0L || !NativeRustBridge.isLoaded) return
        viewModelScope.launch {
            val detail = withContext(PTBugFinderApp.boundedComputeDispatcher) {
                val raw = NativeRustBridge.nativeGetSliceDetails(handle, sliceId)
                val obj = runCatching { JSONObject(raw) }.getOrNull() ?: return@withContext null
                if (obj.has("error")) return@withContext null
                val argsList = buildList {
                    val arr = obj.optJSONArray("args")
                    if (arr != null) {
                        for (i in 0 until arr.length()) {
                            val a = arr.optJSONObject(i) ?: continue
                            add(a.optString("key") to a.optString("value"))
                        }
                    }
                }
                val tsNs = obj.optLong("ts_ns")
                val durMs = obj.optDouble("dur_ms")
                val selfDurMs = obj.optDouble("self_dur_ms")
                val depth = obj.optInt("depth")
                val formattedMetrics = String.format(
                    Locale.US,
                    "dur=%.2f ms · self=%.2f ms · depth=%d · @ %.2f ms",
                    durMs,
                    selfDurMs,
                    depth,
                    tsNs / 1_000_000.0,
                )
                SliceDetailUi(
                    id = obj.optLong("id"),
                    name = obj.optString("name"),
                    category = obj.optString("category"),
                    tsNs = tsNs,
                    durMs = durMs,
                    selfDurMs = selfDurMs,
                    depth = depth,
                    threadName = obj.optString("thread_name"),
                    tid = obj.optInt("tid"),
                    processName = obj.optString("process_name"),
                    args = argsList,
                    formattedMetrics = formattedMetrics,
                )
            } ?: return@launch
            _state.update {
                it.copy(
                    selectedSlice = detail,
                    detailsDrawerVisible = true,
                )
            }
        }
    }

    fun jumpToTimeline(tsNs: Long, durNs: Long, sliceId: Long? = null) {
        val summary = _state.value.summary
        val minSpan = 25_000_000L
        val effectiveDur = durNs.coerceAtLeast(minSpan)
        val pad = effectiveDur / 2L
        val t0 = (tsNs - pad).coerceAtLeast(summary?.startTsNs ?: 0L)
        val t1 = (tsNs + effectiveDur + pad).coerceAtLeast(t0 + minSpan)
        _state.update {
            it.copy(
                activeTab = AppTab.TIMELINE,
                selectedSlice = if (sliceId != null && sliceId > 0L) it.selectedSlice else null,
                detailsDrawerVisible = if (sliceId != null && sliceId > 0L) it.detailsDrawerVisible else false,
            )
        }
        if (NativeRendererBridge.isLoaded) {
            NativeRendererBridge.nativeSetViewMode(NativeRendererBridge.VIEW_MODE_TIMELINE)
            NativeRendererBridge.nativeSetRenderPaused(false)
            NativeRendererBridge.nativeFocusBug(tsNs, durNs.coerceAtLeast(1_000_000L), -1L)
        }
        refreshViewportBuffer(includeFlamegraph = false, overrideStartNs = t0, overrideEndNs = t1)
        if (sliceId != null && sliceId > 0L) {
            loadSliceDetails(sliceId)
        }
    }

    fun jumpToWorstJank() {
        val worst = _state.value.report.findings
            .filter { it.severity == "Critical" || it.category.contains("Jank", ignoreCase = true) || it.category.contains("ANR", ignoreCase = true) }
            .maxByOrNull { it.durNs }
        if (worst != null) {
            jumpToTimeline(worst.tsNs, worst.durNs, worst.sliceId)
            postStatus("Jumped to ${worst.title}")
        } else {
            postStatus("No jank or critical findings yet")
        }
    }

    fun searchTrace(query: String) {
        _state.update { it.copy(searchQuery = query) }
        if (query.startsWith(">")) {
            _state.update { it.copy(showCommandPalette = true, searchResults = emptyList()) }
            return
        }
        val handle = _state.value.traceHandle
        if (handle <= 0L || query.length < 2 || !NativeRustBridge.isLoaded) {
            _state.update { it.copy(searchResults = emptyList()) }
            return
        }
        viewModelScope.launch {
            val raw = withContext(PTBugFinderApp.boundedComputeDispatcher) {
                NativeRustBridge.nativeSearchTrace(handle, query, 40)
            }
            val arr = runCatching { JSONArray(raw) }.getOrNull() ?: return@launch
            val hits = buildList(8) {
                for (i in 0 until arr.length().coerceAtMost(8)) {
                    val o = arr.optJSONObject(i) ?: continue
                    add(SearchHitUi(o.optString("kind"), o.optLong("id"), o.optLong("ts_ns"), o.optDouble("dur_ms"), o.optString("label"), o.optString("detail")))
                }
            }
            _state.update { it.copy(searchResults = hits) }
        }
    }

    fun runSql(customSql: String? = null) {
        val handle = _state.value.traceHandle
        val query = (customSql ?: _state.value.sqlText).trim()
        if (query.isEmpty()) return
        if (customSql != null) _state.update { it.copy(sqlText = query) }
        if (handle <= 0L || !NativeRustBridge.isLoaded) {
            postStatus("Open a trace before running SQL")
            return
        }
        viewModelScope.launch {
            _state.update { it.copy(isRunningSql = true) }
            val raw = withContext(PTBugFinderApp.boundedComputeDispatcher) {
                NativeRustBridge.nativeExecuteSql(handle, query, 500)
            }
            val obj = runCatching { JSONObject(raw) }.getOrNull()
            val result = if (obj == null) {
                SqlResultUi(error = "Invalid JSON response")
            } else if (obj.has("error")) {
                SqlResultUi(error = obj.optString("error"))
            } else {
                val cols = buildList {
                    val c = obj.optJSONArray("columns")
                    if (c != null) for (i in 0 until c.length()) add(c.optString(i))
                }
                val rows = buildList {
                    val r = obj.optJSONArray("rows")
                    if (r != null) {
                        for (i in 0 until r.length()) {
                            val rowArr = r.optJSONArray(i) ?: continue
                            add(buildList { for (j in 0 until rowArr.length()) add(rowArr.optString(j)) })
                        }
                    }
                }
                SqlResultUi(cols, rows, obj.optDouble("elapsed_ms"), obj.optBoolean("truncated"), obj.optInt("row_count"))
            }
            _state.update { it.copy(sqlResult = result, isRunningSql = false) }
        }
    }

    fun runSqlPreset(presetId: String) {
        val sql = when (presetId) {
            "top_slices" -> "SELECT name, COUNT(*) AS cnt, ROUND(SUM(DUR_MS(dur)),2) AS sum_ms, ROUND(MAX(DUR_MS(dur)),2) AS max_ms FROM slice GROUP BY name ORDER BY sum_ms DESC LIMIT 50;"
            "jank_frames" -> "SELECT TS_REL_MS(ts) AS ts_ms, DUR_MS(dur) AS dur_ms, pid, layer_name, jank_label FROM frame_timeline WHERE is_expected = 0 AND jank_type != 0 ORDER BY dur DESC LIMIT 80;"
            "slow_binders" -> "SELECT TS_REL_MS(ts) AS ts_ms, DUR_MS(dur) AS dur_ms, server_pid, interface_name FROM binder_txns ORDER BY dur DESC LIMIT 80;"
            "errors" -> "SELECT TS_REL_MS(ts) AS ts_ms, prio, tag, msg FROM android_logs WHERE prio >= 5 ORDER BY ts ASC LIMIT 120;"
            else -> "SELECT id, name, track_type, unit FROM track ORDER BY id ASC LIMIT 100;"
        }
        runSql(sql)
    }

    fun runPivot() {
        val st = _state.value
        if (st.traceHandle <= 0L || !NativeRustBridge.isLoaded) return
        viewModelScope.launch {
            val cfg = JSONObject()
                .put("group_by", st.pivotGroupBy)
                .put("sort_by", st.pivotSortBy)
                .put("limit", 100)
                .put("track_ids", JSONArray())
                .apply { st.selectedUpid?.let { put("upid", it) } }
                .toString()
            val raw = withContext(PTBugFinderApp.boundedComputeDispatcher) {
                NativeRustBridge.nativeRunPivot(st.traceHandle, cfg)
            }
            val arr = runCatching { JSONArray(raw) }.getOrNull() ?: return@launch
            val rows = buildList {
                for (i in 0 until arr.length()) {
                    val o = arr.optJSONObject(i) ?: continue
                    add(
                        PivotRowUi(
                            groupKey = o.optString("group_key"),
                            count = o.optLong("count"),
                            sumDurMs = o.optDouble("sum_dur_ms"),
                            avgDurMs = o.optDouble("avg_dur_ms"),
                            maxDurMs = o.optDouble("max_dur_ms"),
                            p95DurMs = o.optDouble("p95_dur_ms"),
                            selfTimeMs = o.optDouble("self_time_ms"),
                        )
                    )
                }
            }
            _state.update { it.copy(pivotRows = rows) }
        }
    }

    fun refreshFlamegraph() {
        val st = _state.value
        val handle = st.traceHandle
        if (handle <= 0L || !NativeRustBridge.isLoaded) return
        val upid = st.selectedUpid?.takeIf { it > 0L }
        val trimmedQuery = st.flamePivotQuery.trim()
        val flameKey = LastFlameConfigKey(
            handle = handle,
            targetUpid = upid,
            source = st.flameSource,
            query = trimmedQuery,
        )
        if (flameKey == lastFlameConfigKey) {
            if (lastUploadedHandle == handle &&
                lastUploadedUpid == upid &&
                lastUploadedIncludeFlame &&
                lastUploadedBytes > 0
            ) {
                return
            }
            refreshViewportBuffer(includeFlamegraph = true, forceReload = false)
            return
        }
        viewModelScope.launch {
            val cfg = JSONObject()
                .put("source", st.flameSource)
                .put("max_depth", 64)
                .apply {
                    upid?.let { put("upid", it) }
                    if (trimmedQuery.startsWith("P:", ignoreCase = true)) {
                        put("pivot", trimmedQuery.substring(2).trim())
                    } else if (trimmedQuery.isNotEmpty()) {
                        put("search", trimmedQuery)
                    }
                }
                .toString()
            val raw = withContext(PTBugFinderApp.boundedComputeDispatcher) {
                NativeRustBridge.nativeBuildFlamegraph(handle, cfg)
            }
            val obj = runCatching { JSONObject(raw) }.getOrNull() ?: return@launch
            if (obj.has("error")) return@launch
            val nodesArr = obj.optJSONArray("nodes")
            val hotspots = mutableListOf<Pair<String, Double>>()
            if (nodesArr != null) {
                for (i in 0 until nodesArr.length().coerceAtMost(200)) {
                    val n = nodesArr.optJSONObject(i) ?: continue
                    val name = n.optString("name")
                    val selfV = n.optDouble("self_value", 0.0)
                    if (name.isNotEmpty() && selfV > 0.0) hotspots.add(name to selfV)
                }
            }
            val sorted = hotspots.sortedByDescending { it.second }.take(12)
            lastFlameConfigKey = flameKey
            _state.update {
                it.copy(
                    flameTotalValue = obj.optDouble("total_value"),
                    flameUnit = obj.optString("unit", "ms"),
                    flameNodeCount = nodesArr?.length() ?: 0,
                    flameTopHotspots = sorted,
                )
            }
            refreshViewportBuffer(includeFlamegraph = true, forceReload = false)
        }
    }

    // --- AI Provider Management & Streaming ---

    fun selectAiProvider(providerId: String) {
        val preset = BUILTIN_AI_PROVIDERS.firstOrNull { it.id == providerId } ?: return
        viewModelScope.launch(PTBugFinderApp.boundedIoDispatcher) {
            PTBugFinderApp.keyStoreReady.await()
            keyStore.saveSetting("provider_id", preset.id)
            val url = keyStore.getCachedSetting("base_url_${preset.id}", preset.defaultBaseUrl)
            val model = keyStore.getCachedSetting("model_${preset.id}", preset.defaultModel)
            val key = keyStore.getCachedSecret("api_key_${preset.id}")
            _state.update {
                it.copy(
                    selectedProviderId = preset.id,
                    providerBaseUrl = url,
                    providerModelId = model,
                    providerApiKey = key,
                    discoveredModels = emptyList(),
                    needsLocalNetworkPermission = shouldRequestLocalNet(url),
                )
            }
        }
    }

    fun selectSecondaryProvider(providerId: String) {
        _state.update { it.copy(secondaryProviderId = providerId) }
    }

    fun updateProviderConfig(baseUrl: String, apiKey: String, modelId: String) {
        val id = _state.value.selectedProviderId
        _state.update {
            it.copy(
                providerBaseUrl = baseUrl,
                providerApiKey = apiKey,
                providerModelId = modelId,
                needsLocalNetworkPermission = shouldRequestLocalNet(baseUrl),
            )
        }
        viewModelScope.launch(PTBugFinderApp.boundedIoDispatcher) {
            keyStore.saveSetting("base_url_$id", baseUrl)
            keyStore.saveSetting("model_$id", modelId)
            keyStore.saveSecret("api_key_$id", apiKey)
        }
    }

    fun discoverModels() {
        val st = _state.value
        if (shouldRequestLocalNet(st.providerBaseUrl)) {
            _state.update { it.copy(needsLocalNetworkPermission = true) }
            return
        }
        if (!NativeRustBridge.isLoaded) {
            postStatus("Rust networking engine not bundled")
            return
        }
        viewModelScope.launch {
            _state.update { it.copy(isFetchingModels = true, aiError = null) }
            val cfg = buildProviderJson(st.selectedProviderId, st.providerBaseUrl, st.providerApiKey, st.providerModelId)
            val raw = withContext(PTBugFinderApp.boundedIoDispatcher) { NativeRustBridge.nativeFetchProviderModels(cfg.toString()) }
            val obj = runCatching { JSONObject(raw) }.getOrNull()
            val errCode = obj?.optString("error_code").orEmpty()
            if (errCode == "LOCAL_NETWORK_PERMISSION_REQUIRED") {
                _state.update { it.copy(isFetchingModels = false, needsLocalNetworkPermission = true) }
                return@launch
            }
            val models = buildList {
                val arr = obj?.optJSONArray("models")
                if (arr != null) {
                    for (i in 0 until arr.length()) {
                        val m = arr.optJSONObject(i) ?: continue
                        add(AiModelUi(m.optString("id"), m.optString("display_name", m.optString("id")), m.optBoolean("is_free")))
                    }
                }
            }
            _state.update {
                it.copy(
                    discoveredModels = models,
                    isFetchingModels = false,
                    aiError = obj?.optString("error")?.takeIf { e -> e.isNotEmpty() && e != "null" },
                )
            }
        }
    }

    fun startAiAnalysis(
        mode: String = "full_audit",
        sliceId: Long? = null,
        customQuestion: String? = null,
        useSecondOpinion: Boolean = false,
    ) {
        val st = _state.value
        if (st.traceHandle <= 0L) {
            postStatus("Open a .perfetto-trace first")
            return
        }
        if (!NativeRustBridge.isLoaded) {
            postStatus("Rust AI engine not bundled")
            return
        }
        if (shouldRequestLocalNet(st.providerBaseUrl)) {
            _state.update { it.copy(needsLocalNetworkPermission = true) }
            return
        }
        if (mode != "natural_language_to_sql") {
            _state.update { it.copy(activeTab = AppTab.AI_ASSISTANT) }
            if (NativeRendererBridge.isLoaded) {
                NativeRendererBridge.nativeSetRenderPaused(true)
            }
        }
        aiBuffer.clear()
        val req = JSONObject()
            .put("provider", buildProviderJson(st.selectedProviderId, st.providerBaseUrl, st.providerApiKey, st.providerModelId))
            .put("mode", mode)
            .put("budget", st.tokenBudget.wireName)
            .put(
                "focus",
                JSONObject().apply {
                    sliceId?.let { put("slice_id", it) }
                    st.selectedUpid?.let { put("target_upid", it) }
                    val q = customQuestion ?: st.aiQuestion.takeIf { it.isNotBlank() }
                    q?.let { put("user_question", it) }
                },
            )
        _state.update { it.copy(aiStreaming = true, aiResponseText = "", aiError = null) }
        val callback = object : AiStreamCallback {
            override fun onChunk(delta: String) {
                viewModelScope.launch(Dispatchers.Main.immediate) {
                    aiBuffer.append(delta)
                    _state.update { it.copy(aiResponseText = aiBuffer.toString()) }
                }
            }

            override fun onComplete(fullResponse: String) {
                viewModelScope.launch(Dispatchers.Main.immediate) {
                    val final = if (fullResponse.isNotEmpty()) fullResponse else aiBuffer.toString()
                    if (mode == "natural_language_to_sql") {
                        val cleaned = final.trim().removePrefix("```sql").removePrefix("```").removeSuffix("```").trim()
                        _state.update { it.copy(aiStreaming = false, aiActiveJobId = -1L, sqlText = cleaned, statusMessage = "AI generated SQL query") }
                    } else {
                        _state.update { it.copy(aiStreaming = false, aiActiveJobId = -1L, aiResponseText = final) }
                    }
                }
            }

            override fun onError(code: String, message: String) {
                viewModelScope.launch(Dispatchers.Main.immediate) {
                    if (code == "LOCAL_NETWORK_PERMISSION_REQUIRED") {
                        _state.update { it.copy(aiStreaming = false, aiActiveJobId = -1L, needsLocalNetworkPermission = true, aiError = message) }
                    } else {
                        _state.update { it.copy(aiStreaming = false, aiActiveJobId = -1L, aiError = "$code: $message") }
                    }
                }
            }
        }
        viewModelScope.launch(PTBugFinderApp.boundedIoDispatcher) {
            if (useSecondOpinion) {
                PTBugFinderApp.keyStoreReady.await()
                val secPreset = BUILTIN_AI_PROVIDERS.firstOrNull { it.id == st.secondaryProviderId } ?: BUILTIN_AI_PROVIDERS[1]
                req.put(
                    "secondary_provider",
                    buildProviderJson(
                        secPreset.id,
                        keyStore.getCachedSetting("base_url_${secPreset.id}", secPreset.defaultBaseUrl),
                        keyStore.getCachedSecret("api_key_${secPreset.id}"),
                        keyStore.getCachedSetting("model_${secPreset.id}", secPreset.defaultModel),
                    ),
                )
            }
            val jobId = NativeRustBridge.nativeStartAiAnalysis(st.traceHandle, req.toString(), callback)
            if (jobId > 0L) {
                _state.update { it.copy(aiActiveJobId = jobId) }
            } else {
                _state.update { it.copy(aiStreaming = false, aiError = "Failed to start AI request ($jobId)") }
            }
        }
    }

    fun cancelAiAnalysis() {
        val jobId = _state.value.aiActiveJobId
        if (jobId > 0L && NativeRustBridge.isLoaded) {
            NativeRustBridge.nativeCancelAiAnalysis(jobId)
        }
        _state.update { it.copy(aiStreaming = false, aiActiveJobId = -1L) }
    }

    // --- Copy & Export (Explicit FLAG_GRANT_READ_URI_PERMISSION on ALL share intents) ---

    fun copyRawText(label: String, text: String) {
        if (text.isBlank()) {
            postStatus("Nothing to copy for $label")
            return
        }
        _copyEvents.tryEmit(label to text)
    }

    fun onCopyResult(label: String, byteLen: Long, succeeded: Boolean, tooLarge: Boolean) {
        when {
            succeeded -> postStatus("Copied $label (${formatBytes(byteLen)})")
            tooLarge -> postStatus("Too large for clipboard (${formatBytes(byteLen)}) — use Save (.txt)")
            else -> postStatus("Could not copy $label to clipboard")
        }
    }

    fun copyBugFinding(bug: BugFindingUi) {
        val text = buildString {
            appendLine("[${bug.severity}] ${bug.category}: ${bug.title}")
            appendLine("Thread: ${bug.threadName} (tid=${bug.tid}) | ts=${bug.tsNs / 1_000_000.0} ms | dur=${bug.durNs / 1_000_000.0} ms")
            appendLine("Evidence: ${bug.evidenceSummary}")
            appendLine("Root Cause: ${bug.rootCause}")
            appendLine("Fix: ${bug.improvementAction}")
        }
        copyRawText("bug report", text)
    }

    fun copySliceContext(slice: SliceDetailUi) {
        val text = buildString {
            appendLine("Slice: ${slice.name} (${slice.category})")
            appendLine("Process: ${slice.processName} | Thread: ${slice.threadName} (tid=${slice.tid})")
            appendLine("Start: ${slice.tsNs / 1_000_000.0} ms | Duration: ${slice.durMs} ms | Self: ${slice.selfDurMs} ms | Depth: ${slice.depth}")
            if (slice.args.isNotEmpty()) {
                appendLine("Args:")
                slice.args.forEach { (k, v) -> appendLine("  - $k = $v") }
            }
        }
        copyRawText("slice context", text)
    }

    fun copyReport(
        context: Context,
        format: String = ExportFormatSpec.SELECTED_APP_BUGS_TXT.wireName,
        targetUpid: Long? = _state.value.selectedUpid,
        dataset: String = "bugs",
    ) {
        val st = _state.value
        val handle = st.traceHandle
        val effectiveUpid = targetUpid?.takeIf { it > 0L } ?: -1L
        Log.i(
            UI_LOG_TAG,
            "copyReport invoked: handle=$handle format=$format targetUpid=$effectiveUpid dataset=$dataset",
        )
        if (handle <= 0L || !NativeRustBridge.isLoaded) {
            val msg = if (!NativeRustBridge.isLoaded) {
                "Rust engine not loaded"
            } else {
                "Open a trace first"
            }
            Log.e(UI_LOG_TAG, "copyReport aborted: $msg (handle=$handle)")
            postStatus(msg)
            return
        }
        val spec = ExportFormatSpec.entries.firstOrNull { it.wireName == format }
            ?: ExportFormatSpec.SELECTED_APP_BUGS_TXT
        val opts = buildExportOptionsJson(
            spec = spec,
            dataset = dataset,
            forClipboard = true,
            targetUpidOverride = effectiveUpid,
        )
        _state.update { it.copy(isExporting = true) }
        viewModelScope.launch {
            try {
                val raw = withContext(PTBugFinderApp.boundedIoDispatcher) {
                    try {
                        NativeRustBridge.nativeGenerateCopyPayload(handle, opts)
                    } catch (t: Throwable) {
                        Log.e(UI_LOG_TAG, "nativeGenerateCopyPayload threw exception", t)
                        null
                    }
                }
                if (raw.isNullOrBlank()) {
                    val errMsg = "Copy failed: native engine returned empty response"
                    Log.e(UI_LOG_TAG, errMsg)
                    postStatus(errMsg)
                    return@launch
                }
                val obj = runCatching { JSONObject(raw) }.getOrNull()
                if (obj == null) {
                    val errMsg = "Copy failed: invalid JSON response (${raw.take(120)})"
                    Log.e(UI_LOG_TAG, errMsg)
                    postStatus(errMsg)
                    return@launch
                }
                val ok = obj.optBoolean("ok", false)
                val text = obj.optString("text", "")
                val bytes = obj.optLong("bytes", text.toByteArray(Charsets.UTF_8).size.toLong())
                val findingCount = obj.optInt("findingCount", 0)
                val truncated = obj.optBoolean("truncated", false)
                val appLabel = obj.optString("appLabel", "").ifBlank {
                    st.selectedProcess?.primaryLabel ?: "All Apps"
                }
                val err = obj.optString("error").takeIf { it.isNotBlank() && it != "null" }
                Log.i(
                    UI_LOG_TAG,
                    "nativeGenerateCopyPayload -> ok=$ok bytes=$bytes findings=$findingCount truncated=$truncated app=$appLabel err=$err",
                )
                if (!ok || text.isBlank()) {
                    val msg = err ?: "Generated report was empty for ${spec.label}"
                    Log.e(UI_LOG_TAG, "copyReport failed: $msg")
                    postStatus("Copy failed: $msg")
                    return@launch
                }
                withContext(Dispatchers.Main) {
                    val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                    if (cm == null) {
                        Log.e(UI_LOG_TAG, "ClipboardManager unavailable")
                        postStatus("Could not access clipboard")
                        return@withContext
                    }
                    try {
                        cm.setPrimaryClip(ClipData.newPlainText("PT Bug Finder Report", text))
                        val truncSuffix = if (truncated) " · truncated" else ""
                        postStatus("Copied ${formatBytes(bytes)} ($findingCount bugs — $appLabel$truncSuffix)")
                    } catch (t: TransactionTooLargeException) {
                        Log.e(UI_LOG_TAG, "Clipboard TransactionTooLargeException (${formatBytes(bytes)})", t)
                        postStatus("Report too large for clipboard (${formatBytes(bytes)}) — use Save App Bugs (.txt)")
                    } catch (t: Throwable) {
                        Log.e(UI_LOG_TAG, "Clipboard setPrimaryClip failed", t)
                        postStatus("Copy failed: ${t.message ?: t::class.java.simpleName}")
                    }
                }
            } finally {
                _state.update { it.copy(isExporting = false) }
            }
        }
    }

    fun copyGeneratedPayload(
        context: Context,
        format: ExportFormatSpec,
        dataset: String = "bugs",
    ) {
        copyReport(
            context = context,
            format = format.wireName,
            targetUpid = if (format == ExportFormatSpec.ALL_APPS_BUGS_TXT) -1L else _state.value.selectedUpid,
            dataset = dataset,
        )
    }

    fun suggestedExportFileName(spec: ExportFormatSpec): String {
        return when (spec) {
            ExportFormatSpec.ALL_APPS_BUGS_TXT -> "all-apps-bugs-ai-report.txt"
            ExportFormatSpec.SELECTED_APP_BUGS_TXT -> {
                val rawPkg = _state.value.selectedProcess?.primaryLabel.orEmpty()
                val safePkg = rawPkg
                    .replace(Regex("[^A-Za-z0-9._-]"), "_")
                    .trim('_')
                    .take(64)
                    .ifEmpty { "selected-app" }
                "$safePkg-bugs-ai-report.txt"
            }
            else -> "pt_bug_finder_report.${spec.fileExt}"
        }
    }

    fun exportToSafUri(uri: Uri) {
        val req = consumePendingExport()
        Log.i(
            UI_LOG_TAG,
            "exportToSafUri: uri=$uri format=${req.format.wireName} targetUpid=${req.targetUpid} dataset=${req.dataset}",
        )
        val opts = buildExportOptionsJson(
            spec = req.format,
            dataset = req.dataset,
            forClipboard = false,
            targetUpidOverride = req.targetUpid,
        )
        exportToUri(contentResolver, uri, opts)
    }

    fun exportToUri(
        contentResolver: ContentResolver,
        uri: Uri,
        optionsJson: String,
    ) {
        val handle = _state.value.traceHandle
        if (handle <= 0L || !NativeRustBridge.isLoaded) {
            val msg = if (!NativeRustBridge.isLoaded) "Rust engine not loaded" else "Open a trace first"
            Log.e(UI_LOG_TAG, "exportToUri aborted: $msg (handle=$handle)")
            postStatus(msg)
            return
        }
        _state.update { it.copy(isExporting = true) }
        viewModelScope.launch {
            val status = try {
                withContext(PTBugFinderApp.boundedIoDispatcher) {
                    val tmpFile = File(cacheDirLazy, "export_${System.nanoTime()}.tmp")
                    try {
                        val resultJson = NativeRustBridge.nativeExportToPath(handle, optionsJson, tmpFile.absolutePath)
                        Log.i(UI_LOG_TAG, "nativeExportToPath -> $resultJson, tmpLen=${tmpFile.length()}")
                        val obj = runCatching { JSONObject(resultJson) }.getOrNull()
                        val ok = obj?.optBoolean("ok", false) == true
                        val findingCount = obj?.optInt("findingCount", 0) ?: 0
                        val errMsg = obj?.optString("error")?.takeIf { it.isNotBlank() && it != "null" }
                        if (!ok || !tmpFile.exists() || tmpFile.length() <= 0L) {
                            val detail = errMsg ?: "Generated file was empty (tmpLen=${tmpFile.length()})"
                            Log.e(UI_LOG_TAG, "Export validation failed: $detail raw=$resultJson")
                            return@withContext "Export failed: $detail"
                        }
                        // Copy via ContentResolver OutputStream WITHOUT detachFd() so Android SAF
                        // DocumentsProvider receives the ParcelFileDescriptor peer close commit signal.
                        val outStream = contentResolver.openOutputStream(uri, "wt")
                            ?: contentResolver.openOutputStream(uri, "w")
                            ?: throw IOException("Storage provider refused write stream for $uri")
                        val copiedBytes = outStream.use { out ->
                            val copied = FileInputStream(tmpFile).use { fis ->
                                fis.buffered(65536).use { input ->
                                    input.copyTo(out, 65536)
                                }
                            }
                            out.flush()
                            copied
                        }
                        if (copiedBytes <= 0L) {
                            val msg = "Export failed: copied 0 bytes to storage provider"
                            Log.e(UI_LOG_TAG, msg)
                            return@withContext msg
                        }
                        Log.i(
                            UI_LOG_TAG,
                            "SAF export committed OK: uri=$uri copiedBytes=$copiedBytes findings=$findingCount",
                        )
                        "Saved ${formatBytes(copiedBytes)} ($findingCount bugs)"
                    } catch (e: Exception) {
                        val msg = e.message ?: e::class.java.simpleName
                        Log.e(UI_LOG_TAG, "exportToUri failed for $uri: $msg", e)
                        "Export failed: $msg"
                    } finally {
                        runCatching { tmpFile.delete() }
                    }
                }
            } finally {
                _state.update { it.copy(isExporting = false) }
            }
            postStatus(status)
        }
    }

    fun shareExport(context: Context, format: ExportFormatSpec, dataset: String = "bugs") {
        val st = _state.value
        val handle = st.traceHandle
        if (handle <= 0L || !NativeRustBridge.isLoaded) {
            postStatus("Open a trace first")
            return
        }
        val effectiveUpid = if (format == ExportFormatSpec.ALL_APPS_BUGS_TXT) {
            -1L
        } else {
            st.selectedUpid ?: -1L
        }
        Log.i(
            UI_LOG_TAG,
            "shareExport invoked: handle=$handle format=${format.wireName} targetUpid=$effectiveUpid",
        )
        _state.update { it.copy(isExporting = true) }
        viewModelScope.launch {
            val file = try {
                withContext(PTBugFinderApp.boundedIoDispatcher) {
                    val dir = File(cacheDirLazy, "exports").apply { mkdirs() }
                    val cleanName = suggestedExportFileName(format)
                        .replace(Regex("[^A-Za-z0-9._-]"), "_")
                        .trim('_')
                        .ifEmpty { "pt_bug_finder_report.${format.fileExt}" }
                    val target = File(dir, cleanName)
                    val opts = buildExportOptionsJson(
                        spec = format,
                        dataset = dataset,
                        forClipboard = false,
                        targetUpidOverride = effectiveUpid,
                    )
                    val raw = runCatching {
                        NativeRustBridge.nativeExportToPath(handle, opts, target.absolutePath)
                    }.getOrNull()
                    Log.i(UI_LOG_TAG, "shareExport nativeExportToPath -> $raw, fileLen=${target.length()}")
                    val ok = raw != null && runCatching { JSONObject(raw).optBoolean("ok", false) }.getOrDefault(false)
                    if (ok && target.exists() && target.length() > 0L) {
                        target
                    } else {
                        runCatching { target.delete() }
                        null
                    }
                }
            } finally {
                _state.update { it.copy(isExporting = false) }
            } ?: run {
                postStatus("Failed to prepare share file")
                return@launch
            }
            val uri = FileProvider.getUriForFile(context.applicationContext, "$appPackageName.fileprovider", file)
            val sendIntent = Intent(Intent.ACTION_SEND).apply {
                type = format.mimeType
                putExtra(Intent.EXTRA_STREAM, uri)
                clipData = ClipData.newRawUri(format.label, uri)
                // Android 17 mandatory explicit URI read permission grant.
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            val chooser = Intent.createChooser(sendIntent, "Share ${format.label}").apply {
                clipData = ClipData.newRawUri(format.label, uri)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                if (context !is Activity) {
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
            }
            runCatching { context.startActivity(chooser) }
                .onFailure { postStatus("No app available to share ${format.label}") }
        }
    }

    private fun buildExportOptionsJson(
        spec: ExportFormatSpec,
        dataset: String,
        forClipboard: Boolean = false,
        targetUpidOverride: Long? = null,
    ): String {
        val st = _state.value
        val effectiveUpid = targetUpidOverride ?: st.selectedUpid ?: -1L
        return JSONObject()
            .put("format", spec.wireName)
            .put("dataset", dataset)
            .put("asMarkdown", spec.fileExt == "md")
            .put("forClipboard", forClipboard)
            .apply {
                st.summary?.displayName?.takeIf { it.isNotBlank() }?.let { put("traceName", it) }
                when (spec) {
                    ExportFormatSpec.ALL_APPS_BUGS_TXT -> {
                        put("includeSystem", false)
                    }
                    ExportFormatSpec.SELECTED_APP_BUGS_TXT -> {
                        put("targetUpid", effectiveUpid)
                    }
                    else -> {
                        if (effectiveUpid > 0L) {
                            put("targetUpid", effectiveUpid)
                        }
                    }
                }
                if (dataset == "sql") put("sql", st.sqlText)
                if (st.aiResponseText.isNotBlank()) put("aiDiagnosis", st.aiResponseText)
                st.selectedSlice?.let { put("focusTsStartNs", it.tsNs) }
            }
            .toString()
    }

    private fun formatBytes(bytes: Long): String {
        if (bytes < 1024L) return "$bytes B"
        val kb = bytes / 1024.0
        if (kb < 1024.0) return String.format(Locale.US, "%.1f KB", kb)
        val mb = kb / 1024.0
        return String.format(Locale.US, "%.2f MB", mb)
    }

    private fun buildProviderJson(id: String, baseUrl: String, apiKey: String, modelId: String): JSONObject {
        val preset = BUILTIN_AI_PROVIDERS.firstOrNull { it.id == id } ?: BUILTIN_AI_PROVIDERS.first()
        return JSONObject()
            .put("id", preset.id)
            .put("display_name", preset.displayName)
            .put("protocol", preset.protocol)
            .put("base_url", baseUrl.trim())
            .put("api_key", apiKey.trim())
            .put("model_id", modelId.trim())
            .put("temperature", 0.2)
            .put("max_output_tokens", 8192)
    }

    private fun parseAnalysisReport(raw: String): AnalysisReportUi {
        val obj = runCatching { JSONObject(raw) }.getOrNull() ?: return AnalysisReportUi()
        if (obj.has("error")) return AnalysisReportUi()
        val findings = buildList {
            val arr = obj.optJSONArray("findings")
            if (arr != null) {
                for (i in 0 until arr.length()) {
                    val f = arr.optJSONObject(i) ?: continue
                    val severity = f.optString("severity", "Low")
                    val category = f.optString("category")
                    val tsNs = f.optLong("ts_ns")
                    val durNs = f.optLong("dur_ns")
                    val threadName = f.optString("thread_name")
                    val tid = f.optInt("tid")
                    val rootCause = f.optString("root_cause")
                    val rustFormattedTime = f.optString("formattedTime", "").trim()
                    val rustFormattedDur = f.optString("formattedDur", "").trim()
                    val rustShortSubtitle = f.optString("shortSubtitle", "").trim()
                    val formattedDur = if (rustFormattedDur.isNotEmpty()) {
                        rustFormattedDur
                    } else {
                        String.format(Locale.US, "%.2f ms @ %.1f ms", durNs / 1_000_000.0, tsNs / 1_000_000.0)
                    }
                    val formattedTime = if (rustFormattedTime.isNotEmpty()) {
                        rustFormattedTime
                    } else {
                        String.format(Locale.US, "%.3f ms", tsNs / 1_000_000.0)
                    }
                    val shortSubtitle = if (rustShortSubtitle.isNotEmpty()) {
                        rustShortSubtitle
                    } else {
                        "Thread: $threadName (tid=$tid) — $rootCause"
                    }
                    val expandedContext = String.format(
                        Locale.US,
                        "%s (tid=%d) · start=%s · dur=%.3f ms",
                        threadName,
                        tid,
                        formattedTime,
                        durNs / 1_000_000.0,
                    )
                    add(
                        BugFindingUi(
                            id = f.optString("id"),
                            severity = severity,
                            category = category,
                            title = f.optString("title"),
                            tsNs = tsNs,
                            durNs = durNs,
                            threadName = threadName,
                            tid = tid,
                            sliceId = if (f.isNull("slice_id")) null else f.optLong("slice_id"),
                            evidenceSummary = f.optString("evidence_summary"),
                            rootCause = rootCause,
                            improvementAction = f.optString("improvement_action"),
                            formattedTime = formattedTime,
                            formattedDur = formattedDur,
                            shortSubtitle = shortSubtitle,
                            badgeLabel = "${severity.uppercase(Locale.US)} · $category",
                            expandedContextLabel = expandedContext,
                        )
                    )
                }
            }
        }
        val improvements = buildList {
            val arr = obj.optJSONArray("top_improvements")
            if (arr != null) {
                for (i in 0 until arr.length()) {
                    val im = arr.optJSONObject(i) ?: continue
                    val rank = im.optInt("rank")
                    val title = im.optString("title")
                    val findingCount = im.optInt("finding_count")
                    val totalImpactMs = im.optDouble("total_impact_ms")
                    add(
                        ImprovementUi(
                            rank = rank,
                            category = im.optString("category"),
                            priority = im.optString("priority"),
                            title = title,
                            findingCount = findingCount,
                            totalImpactMs = totalImpactMs,
                            action = im.optString("action"),
                            formattedHeader = String.format(
                                Locale.US,
                                "#%d %s (%d× · %.1f ms)",
                                rank,
                                title,
                                findingCount,
                                totalImpactMs,
                            ),
                        )
                    )
                }
            }
        }
        return AnalysisReportUi(
            healthScore = obj.optInt("health_score", 100),
            totalFindings = obj.optInt("total_findings", findings.size),
            criticalCount = obj.optInt("critical_count"),
            highCount = obj.optInt("high_count"),
            mediumCount = obj.optInt("medium_count"),
            lowCount = obj.optInt("low_count"),
            findings = findings,
            improvements = improvements,
        )
    }

    private fun resolveDisplayNameOnIo(uri: Uri): String? {
        return runCatching {
            contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                if (c.moveToFirst() && !c.isNull(0)) c.getString(0) else null
            }
        }.getOrNull() ?: uri.lastPathSegment
    }

    private fun postStatus(msg: String) {
        _state.update { it.copy(statusMessage = msg) }
    }

    companion object {
        private const val UI_LOG_TAG = "PTBugFinderUI"

        /**
         * Supplies non-UI Application dependencies (cacheDir, ContentResolver, packageName,
         * single-key SecureKeyStore, and runtime permission check) without retaining an Application
         * reference inside a ViewModel subclass.
         */
        fun provideFactory(application: Application): ViewModelProvider.Factory {
            val appCtx = application.applicationContext
            return object : ViewModelProvider.Factory {
                @Suppress("UNCHECKED_CAST")
                override fun <T : ViewModel> create(modelClass: Class<T>): T {
                    require(modelClass.isAssignableFrom(MainViewModel::class.java)) {
                        "Unknown ViewModel class: ${modelClass.name}"
                    }
                    return MainViewModel(
                        cacheDirProvider = { appCtx.cacheDir },
                        contentResolver = appCtx.contentResolver,
                        appPackageName = appCtx.packageName,
                        keyStore = PTBugFinderApp.getSecureKeyStore(appCtx),
                        shouldRequestLocalNet = { baseUrl ->
                            LocalNetworkPermissionHelper.shouldRequestPermission(appCtx, baseUrl)
                        },
                        initialDisplayDensity = appCtx.resources.displayMetrics.density.coerceIn(1f, 6f),
                    ) as T
                }
            }
        }
    }
}
