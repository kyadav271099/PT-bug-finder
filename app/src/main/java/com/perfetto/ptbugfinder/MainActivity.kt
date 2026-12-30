package com.perfetto.ptbugfinder

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.List
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Build
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Share
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.NavigationRail
import androidx.compose.material3.NavigationRailItem
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.VerticalDivider
import androidx.compose.material3.adaptive.currentWindowAdaptiveInfoV2
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.window.core.layout.WindowSizeClass
import com.perfetto.ptbugfinder.compat.LocalNetworkPermissionHelper
import com.perfetto.ptbugfinder.nativebridge.NativeRendererBridge
import com.perfetto.ptbugfinder.ui.AppTab
import com.perfetto.ptbugfinder.ui.ExportFormatSpec
import com.perfetto.ptbugfinder.ui.MainUiState
import com.perfetto.ptbugfinder.ui.MainViewModel
import com.perfetto.ptbugfinder.ui.SearchHitUi
import com.perfetto.ptbugfinder.ui.components.CopyExportBottomSheet
import com.perfetto.ptbugfinder.ui.screens.AiAssistantScreen
import com.perfetto.ptbugfinder.ui.screens.AndroidAppPickerSheet
import com.perfetto.ptbugfinder.ui.screens.BugFinderScreen
import com.perfetto.ptbugfinder.ui.screens.FlamegraphInfoScreen
import com.perfetto.ptbugfinder.ui.screens.SqlPivotScreen
import com.perfetto.ptbugfinder.ui.screens.TimelineScreen
import com.perfetto.ptbugfinder.ui.theme.PTBugFinderTheme

class MainActivity : ComponentActivity() {

    private val viewModel: MainViewModel by viewModels()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        // Initialize Vulkan render thread using Activity UI Context display density (never Application).
        if (NativeRendererBridge.isLoaded) {
            NativeRendererBridge.nativeInit(
                applicationContext.cacheDir.absolutePath,
                resources.displayMetrics.density.coerceIn(1f, 6f),
            )
        }
        handleIncomingIntent(intent)
        setContent {
            PTBugFinderTheme {
                PTBugFinderWorkspace(viewModel = viewModel)
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleIncomingIntent(intent)
    }

    private fun handleIncomingIntent(intent: Intent?) {
        if (intent == null) return
        val uri: Uri? = when (intent.action) {
            Intent.ACTION_VIEW -> intent.data ?: extractClipDataUri(intent)
            Intent.ACTION_SEND -> {
                val streamUri = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
                } else {
                    @Suppress("DEPRECATION")
                    intent.getParcelableExtra(Intent.EXTRA_STREAM)
                }
                streamUri ?: extractClipDataUri(intent)
            }
            else -> null
        }
        if (uri != null) {
            viewModel.openTraceUri(uri)
        }
    }

    private fun extractClipDataUri(intent: Intent): Uri? {
        val clip = intent.clipData ?: return null
        return if (clip.itemCount > 0) clip.getItemAt(0)?.uri else null
    }
}

@Composable
private fun PTBugFinderWorkspace(viewModel: MainViewModel) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    val snackbarHost = remember { SnackbarHostState() }
    val uiContext = LocalContext.current
    val windowInfo = currentWindowAdaptiveInfoV2()
    val isExpanded = windowInfo.windowSizeClass.isWidthAtLeastBreakpoint(WindowSizeClass.WIDTH_DP_MEDIUM_LOWER_BOUND)

    val openDocLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.OpenDocument(),
    ) { uri -> uri?.let(viewModel::openTraceUri) }

    val createDocLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.CreateDocument("*/*"),
    ) { uri -> uri?.let(viewModel::exportToSafUri) }

    val localNetLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestPermission(),
    ) { granted ->
        if (granted) {
            viewModel.clearLocalNetworkBanner()
        }
    }

    // Use Activity UI Context for ClipboardManager to avoid Android 17 UiContextUtils non-UI warnings.
    LaunchedEffect(viewModel, uiContext) {
        viewModel.copyEvents.collect { (label, text) ->
            val cm = uiContext.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
            cm?.setPrimaryClip(ClipData.newPlainText(label, text))
        }
    }

    LaunchedEffect(state.statusMessage) {
        val msg = state.statusMessage ?: return@LaunchedEffect
        snackbarHost.showSnackbar(msg)
        viewModel.clearStatusMessage()
    }

    // Use */* so Android SAF never grays out .perfetto-trace / .pftrace files.
    val openTracePicker: () -> Unit = remember(openDocLauncher) {
        { openDocLauncher.launch(arrayOf("*/*")) }
    }

    val triggerSave: (ExportFormatSpec, String) -> Unit = remember(createDocLauncher, viewModel) {
        { spec, dataset ->
            viewModel.setPendingSaveFormat(spec, dataset)
            createDocLauncher.launch("pt_bug_finder_report.${spec.fileExt}")
        }
    }

    Scaffold(
        modifier = Modifier.fillMaxSize(),
        contentWindowInsets = WindowInsets.safeDrawing,
        snackbarHost = { SnackbarHost(snackbarHost) },
        topBar = {
            WorkspaceOmnibox(
                state = state,
                onOpenTrace = openTracePicker,
                onSearchChange = viewModel::searchTrace,
                onOpenAppPicker = { viewModel.setShowProcessPickerSheet(true) },
                onOpenCommands = { viewModel.setShowCommandPalette(true) },
                onOpenExport = { viewModel.setShowCopyExportSheet(true) },
                onSelectSearchHit = { hit ->
                    viewModel.searchTrace("")
                    if (hit.kind == "slice") {
                        viewModel.jumpToTimeline(hit.tsNs, (hit.durMs * 1_000_000.0).toLong(), hit.id)
                    } else {
                        viewModel.jumpToTimeline(hit.tsNs, 5_000_000L, null)
                    }
                },
            )
        },
        bottomBar = {
            if (!isExpanded) {
                NavigationBar(
                    modifier = Modifier.windowInsetsPadding(WindowInsets.navigationBars),
                    tonalElevation = 0.dp,
                ) {
                    AppTab.entries.forEach { tab ->
                        NavigationBarItem(
                            selected = state.activeTab == tab,
                            onClick = { viewModel.selectTab(tab) },
                            icon = { TabIcon(tab) },
                            label = { Text(tab.label, maxLines = 1) },
                            modifier = Modifier.testTag("nav_tab_${tab.name.lowercase()}"),
                        )
                    }
                }
            }
        },
    ) { innerPadding ->
        Row(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding),
        ) {
            if (isExpanded) {
                NavigationRail(modifier = Modifier.fillMaxHeight()) {
                    AppTab.entries.forEach { tab ->
                        NavigationRailItem(
                            selected = state.activeTab == tab,
                            onClick = { viewModel.selectTab(tab) },
                            icon = { TabIcon(tab) },
                            label = { Text(tab.label, maxLines = 1) },
                            modifier = Modifier.testTag("rail_tab_${tab.name.lowercase()}"),
                        )
                    }
                }
                VerticalDivider()
            }

            // On sw>=600dp tablets/foldables/App Bubbles, pair Vulkan Timeline with Live Bug Inspector.
            if (isExpanded && state.activeTab == AppTab.TIMELINE && state.summary != null) {
                TimelineScreen(
                    state = state,
                    isExpanded = true,
                    onOpenTrace = openTracePicker,
                    onDismissError = viewModel::clearLoadError,
                    onToggleSidebar = viewModel::toggleTrackSidebar,
                    onToggleJankOnly = viewModel::toggleJankOnly,
                    onTogglePinMain = viewModel::togglePinMainThreads,
                    onCycleClock = viewModel::cycleTimeDisplayMode,
                    onJumpWorstJank = viewModel::jumpToWorstJank,
                    onHitTest = viewModel::onVulkanHitTest,
                    onSurfaceReady = viewModel::resubmitCurrentViewport,
                    onViewportChanged = viewModel::onViewportGestureMoved,
                    onSelectProcess = viewModel::selectTargetProcess,
                    onOpenAppPicker = { viewModel.setShowProcessPickerSheet(true) },
                    onToggleAppsOnly = viewModel::setProcessPickerAppsOnly,
                    onAskAiSlice = { s ->
                        viewModel.startAiAnalysis(
                            mode = "explain_slice",
                            sliceId = s.id,
                            customQuestion = "Explain slice ${s.name} (${s.durMs} ms) and give concrete fixes.",
                        )
                    },
                    onCopySlice = viewModel::copySliceContext,
                    modifier = Modifier.weight(1.4f).fillMaxHeight(),
                )
                VerticalDivider()
                BugFinderScreen(
                    state = state,
                    onRescan = viewModel::runBugScan,
                    onOpenAppPicker = { viewModel.setShowProcessPickerSheet(true) },
                    onSeverityFilter = viewModel::setSeverityFilter,
                    onCategoryFilter = viewModel::setCategoryFilter,
                    onJumpToBug = { b -> viewModel.jumpToTimeline(b.tsNs, b.durNs, b.sliceId) },
                    onCopyBug = viewModel::copyBugFinding,
                    onAiDeepFix = { b ->
                        viewModel.startAiAnalysis(
                            mode = "full_audit",
                            sliceId = b.sliceId,
                            customQuestion = "Deep-fix bug: [${b.severity}] ${b.title}. Root cause: ${b.rootCause}",
                        )
                    },
                    modifier = Modifier.weight(1f).fillMaxHeight(),
                )
            } else {
                when (state.activeTab) {
                    AppTab.TIMELINE -> TimelineScreen(
                        state = state,
                        isExpanded = isExpanded,
                        onOpenTrace = openTracePicker,
                        onDismissError = viewModel::clearLoadError,
                        onToggleSidebar = viewModel::toggleTrackSidebar,
                        onToggleJankOnly = viewModel::toggleJankOnly,
                        onTogglePinMain = viewModel::togglePinMainThreads,
                        onCycleClock = viewModel::cycleTimeDisplayMode,
                        onJumpWorstJank = viewModel::jumpToWorstJank,
                        onHitTest = viewModel::onVulkanHitTest,
                        onSurfaceReady = viewModel::resubmitCurrentViewport,
                        onViewportChanged = viewModel::onViewportGestureMoved,
                        onSelectProcess = viewModel::selectTargetProcess,
                        onOpenAppPicker = { viewModel.setShowProcessPickerSheet(true) },
                        onToggleAppsOnly = viewModel::setProcessPickerAppsOnly,
                        onAskAiSlice = { s ->
                            viewModel.startAiAnalysis(
                                mode = "explain_slice",
                                sliceId = s.id,
                                customQuestion = "Explain slice ${s.name} (${s.durMs} ms) and give concrete fixes.",
                            )
                        },
                        onCopySlice = viewModel::copySliceContext,
                        modifier = Modifier.weight(1f),
                    )
                    AppTab.BUG_FINDER -> BugFinderScreen(
                        state = state,
                        onRescan = viewModel::runBugScan,
                        onOpenAppPicker = { viewModel.setShowProcessPickerSheet(true) },
                        onSeverityFilter = viewModel::setSeverityFilter,
                        onCategoryFilter = viewModel::setCategoryFilter,
                        onJumpToBug = { b -> viewModel.jumpToTimeline(b.tsNs, b.durNs, b.sliceId) },
                        onCopyBug = viewModel::copyBugFinding,
                        onAiDeepFix = { b ->
                            viewModel.startAiAnalysis(
                                mode = "full_audit",
                                sliceId = b.sliceId,
                                customQuestion = "Deep-fix bug: [${b.severity}] ${b.title}. Root cause: ${b.rootCause}",
                            )
                        },
                        modifier = Modifier.weight(1f),
                    )
                    AppTab.SQL_PIVOT -> SqlPivotScreen(
                        state = state,
                        onSqlChanged = viewModel::setSqlText,
                        onRunSql = { viewModel.runSql() },
                        onRunPreset = viewModel::runSqlPreset,
                        onNlToSql = { q -> viewModel.startAiAnalysis(mode = "natural_language_to_sql", customQuestion = q) },
                        onPivotGroupChange = viewModel::setPivotGroupBy,
                        onPivotSortChange = viewModel::setPivotSortBy,
                        onRunPivot = viewModel::runPivot,
                        onCopyCsv = { ds -> viewModel.copyGeneratedPayload(ExportFormatSpec.CSV, ds) },
                        onExport = triggerSave,
                        modifier = Modifier.weight(1f),
                    )
                    AppTab.FLAMEGRAPH -> FlamegraphInfoScreen(
                        state = state,
                        onSelectSource = viewModel::setFlameSource,
                        onPivotQueryChange = viewModel::setFlamePivotQuery,
                        onApplyPivot = viewModel::refreshFlamegraph,
                        onSurfaceReady = viewModel::resubmitCurrentViewport,
                        modifier = Modifier.weight(1f),
                    )
                    AppTab.AI_ASSISTANT -> AiAssistantScreen(
                        state = state,
                        onSelectProvider = viewModel::selectAiProvider,
                        onUpdateConfig = viewModel::updateProviderConfig,
                        onDiscoverModels = viewModel::discoverModels,
                        onModelSearchChange = viewModel::setModelSearchFilter,
                        onSelectBudget = viewModel::setTokenBudget,
                        onQuestionChange = viewModel::setAiQuestion,
                        onRunFullAudit = { viewModel.startAiAnalysis(mode = "full_audit") },
                        onRunSecondOpinion = { viewModel.startAiAnalysis(mode = "second_opinion", useSecondOpinion = true) },
                        onCancel = viewModel::cancelAiAnalysis,
                        onCopyResponse = { viewModel.copyRawText("AI fix", state.aiResponseText) },
                        onExportReport = { spec -> triggerSave(spec, "bugs") },
                        onRequestLocalNetworkPermission = {
                            localNetLauncher.launch(LocalNetworkPermissionHelper.PERMISSION_ACCESS_LOCAL_NETWORK)
                        },
                        modifier = Modifier.weight(1f),
                    )
                }
            }
        }
    }

    if (state.showCommandPalette) {
        CommandPaletteDialog(
            onDismiss = { viewModel.setShowCommandPalette(false) },
            onJumpWorstJank = viewModel::jumpToWorstJank,
            onRunBugScan = {
                viewModel.runBugScan()
                viewModel.selectTab(AppTab.BUG_FINDER)
            },
            onCycleClock = viewModel::cycleTimeDisplayMode,
            onPinMainThreads = viewModel::togglePinMainThreads,
            onOpenSql = { viewModel.selectTab(AppTab.SQL_PIVOT) },
            onCopyAiPrompt = { viewModel.copyGeneratedPayload(ExportFormatSpec.AI_PROMPT) },
        )
    }

    if (state.showProcessPickerSheet) {
        AndroidAppPickerSheet(
            processes = state.processes,
            selectedUpid = state.selectedUpid,
            query = state.processPickerQuery,
            appsOnly = state.processPickerAppsOnly,
            onQueryChange = viewModel::setProcessPickerQuery,
            onToggleAppsOnly = viewModel::setProcessPickerAppsOnly,
            onSelectProcess = viewModel::selectTargetProcess,
            onDismiss = { viewModel.setShowProcessPickerSheet(false) },
        )
    }

    if (state.showCopyExportSheet) {
        CopyExportBottomSheet(
            onDismiss = { viewModel.setShowCopyExportSheet(false) },
            onCopy = { spec -> viewModel.copyGeneratedPayload(spec) },
            onSaveToDevice = { spec -> triggerSave(spec, "bugs") },
            onShare = { ctx, spec -> viewModel.shareExport(ctx, spec) },
        )
    }
}

@Composable
private fun WorkspaceOmnibox(
    state: MainUiState,
    onOpenTrace: () -> Unit,
    onSearchChange: (String) -> Unit,
    onOpenAppPicker: () -> Unit,
    onOpenCommands: () -> Unit,
    onOpenExport: () -> Unit,
    onSelectSearchHit: (SearchHitUi) -> Unit,
) {
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerLow,
        tonalElevation = 0.dp,
        shadowElevation = 0.dp,
    ) {
        Column {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 8.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                IconButton(
                    onClick = onOpenTrace,
                    modifier = Modifier.testTag("omnibox_open_trace_button"),
                ) {
                    Icon(Icons.Filled.Add, contentDescription = stringResource(R.string.action_open_trace))
                }
                OutlinedTextField(
                    value = state.searchQuery,
                    onValueChange = onSearchChange,
                    placeholder = { Text(stringResource(R.string.search_placeholder), maxLines = 1) },
                    leadingIcon = { Icon(Icons.Filled.Search, contentDescription = null) },
                    singleLine = true,
                    modifier = Modifier.weight(1f).testTag("omnibox_search_input"),
                )
                IconButton(
                    onClick = onOpenAppPicker,
                    modifier = Modifier.testTag("process_picker_button"),
                ) {
                    Icon(Icons.Filled.Info, contentDescription = "Pick target Android app")
                }
                IconButton(
                    onClick = onOpenCommands,
                    modifier = Modifier.testTag("command_palette_button"),
                ) {
                    Icon(Icons.Filled.Build, contentDescription = stringResource(R.string.action_command_palette))
                }
                IconButton(
                    onClick = onOpenExport,
                    modifier = Modifier.testTag("copy_export_button"),
                ) {
                    Icon(Icons.Filled.Share, contentDescription = stringResource(R.string.action_copy_export))
                }
            }

            if (state.searchResults.isNotEmpty()) {
                LazyColumn(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 16.dp, vertical = 4.dp)
                        .testTag("search_results_list"),
                ) {
                    items(
                        items = state.searchResults.take(6),
                        key = { "${it.kind}_${it.id}_${it.tsNs}" },
                    ) { hit ->
                        TextButton(
                            onClick = { onSelectSearchHit(hit) },
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Text(
                                text = "[${hit.kind}] ${hit.label} — ${hit.detail}",
                                maxLines = 1,
                                modifier = Modifier.fillMaxWidth(),
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun CommandPaletteDialog(
    onDismiss: () -> Unit,
    onJumpWorstJank: () -> Unit,
    onRunBugScan: () -> Unit,
    onCycleClock: () -> Unit,
    onPinMainThreads: () -> Unit,
    onOpenSql: () -> Unit,
    onCopyAiPrompt: () -> Unit,
) {
    val actions = listOf(
        "Jump to Worst Jank" to onJumpWorstJank,
        "Run Bug Scan" to onRunBugScan,
        "Toggle Trace / Boot / Wall Time" to onCycleClock,
        "Pin Main Threads" to onPinMainThreads,
        "Open SQL Console" to onOpenSql,
        "Copy AI Fix Prompt" to onCopyAiPrompt,
    )
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Command Palette") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                actions.forEach { (label, action) ->
                    TextButton(
                        onClick = {
                            onDismiss()
                            action()
                        },
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Text(label, modifier = Modifier.fillMaxWidth())
                    }
                }
            }
        },
        confirmButton = {
            TextButton(onClick = onDismiss) {
                Text(stringResource(R.string.action_close))
            }
        },
    )
}

@Composable
private fun TabIcon(tab: AppTab) {
    val icon = when (tab) {
        AppTab.TIMELINE -> Icons.AutoMirrored.Filled.List
        AppTab.BUG_FINDER -> Icons.Filled.Warning
        AppTab.SQL_PIVOT -> Icons.Filled.Build
        AppTab.FLAMEGRAPH -> Icons.Filled.Info
        AppTab.AI_ASSISTANT -> Icons.AutoMirrored.Filled.Send
    }
    Icon(icon, contentDescription = tab.label)
}
