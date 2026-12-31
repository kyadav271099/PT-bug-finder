package com.perfetto.ptbugfinder

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.TransactionTooLargeException
import android.util.Log
import android.view.View
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.List
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Build
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Share
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.NavigationRail
import androidx.compose.material3.NavigationRailItem
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Snackbar
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.VerticalDivider
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.perfetto.ptbugfinder.compat.LocalNetworkPermissionHelper
import com.perfetto.ptbugfinder.nativebridge.NativeRendererBridge
import com.perfetto.ptbugfinder.ui.AppTab
import com.perfetto.ptbugfinder.ui.ExportFormatSpec
import com.perfetto.ptbugfinder.ui.MainUiState
import com.perfetto.ptbugfinder.ui.MainViewModel
import com.perfetto.ptbugfinder.ui.PendingExportRequest
import com.perfetto.ptbugfinder.ui.SearchHitUi
import com.perfetto.ptbugfinder.ui.components.CopyExportBottomSheet
import com.perfetto.ptbugfinder.ui.components.VulkanTimelineSurfaceView
import com.perfetto.ptbugfinder.ui.screens.AiAssistantScreen
import com.perfetto.ptbugfinder.ui.screens.AndroidAppPickerSheet
import com.perfetto.ptbugfinder.ui.screens.BugFinderScreen
import com.perfetto.ptbugfinder.ui.screens.FlamegraphInfoScreen
import com.perfetto.ptbugfinder.ui.screens.SqlPivotScreen
import com.perfetto.ptbugfinder.ui.screens.TimelineScreen
import com.perfetto.ptbugfinder.ui.theme.PTBugFinderTheme
import com.perfetto.ptbugfinder.ui.theme.PtSemanticColors

private val FlatOverlayShape = RoundedCornerShape(8.dp)

class MainActivity : ComponentActivity() {

    private val viewModel: MainViewModel by viewModels {
        MainViewModel.provideFactory(application)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
        )
        WindowCompat.getInsetsController(window, window.decorView).apply {
            isAppearanceLightStatusBars = false
            isAppearanceLightNavigationBars = false
        }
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

    override fun onResume() {
        super.onResume()
        val tab = viewModel.state.value.activeTab
        if (NativeRendererBridge.isLoaded) {
            val isCanvasTab = tab == AppTab.TIMELINE || tab == AppTab.FLAMEGRAPH
            NativeRendererBridge.nativeSetViewMode(
                if (tab == AppTab.FLAMEGRAPH) {
                    NativeRendererBridge.VIEW_MODE_FLAMEGRAPH
                } else {
                    NativeRendererBridge.VIEW_MODE_TIMELINE
                },
            )
            NativeRendererBridge.nativeSetRenderPaused(!isCanvasTab)
        }
    }

    override fun onPause() {
        if (NativeRendererBridge.isLoaded) {
            NativeRendererBridge.nativeSetRenderPaused(true)
        }
        super.onPause()
    }

    override fun onDestroy() {
        if (NativeRendererBridge.isLoaded) {
            NativeRendererBridge.nativeSetRenderPaused(true)
            if (isFinishing) {
                NativeRendererBridge.nativeDestroy()
            }
        }
        super.onDestroy()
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
    val rootView = LocalView.current
    val focusManager = LocalFocusManager.current
    val keyboardController = LocalSoftwareKeyboardController.current
    // Zero-overhead sw>=600dp check avoids WindowExtensionsImpl / UiContextUtils warnings on Android 17.
    val isExpanded = LocalConfiguration.current.screenWidthDp >= 600
    val hasTrace = state.summary != null
    val isCanvasTab = state.activeTab == AppTab.TIMELINE || state.activeTab == AppTab.FLAMEGRAPH

    val clearFocusAndHideKeyboard: () -> Unit = remember(focusManager, keyboardController, viewModel, rootView) {
        {
            val searchFocused = viewModel.state.value.isSearchFocused
            val imeVisible = isImeVisible(rootView)
            if (searchFocused || imeVisible) {
                if (searchFocused) {
                    focusManager.clearFocus(force = true)
                    viewModel.setSearchFocused(false)
                } else {
                    focusManager.clearFocus(force = false)
                }
                if (imeVisible) {
                    keyboardController?.hide()
                }
            }
        }
    }

    DisposableEffect(clearFocusAndHideKeyboard) {
        onDispose {
            clearFocusAndHideKeyboard()
        }
    }

    var hasCompletedInitialTabSync by remember { mutableStateOf(false) }

    // Keep the single permanent Vulkan SurfaceView's mode and vsync pause flag strictly synced to activeTab,
    // and dismiss any active TextField focus/IME only on real tab switches (never on cold launch).
    LaunchedEffect(state.activeTab) {
        if (hasCompletedInitialTabSync) {
            clearFocusAndHideKeyboard()
        } else {
            hasCompletedInitialTabSync = true
        }
        if (NativeRendererBridge.isLoaded) {
            when (state.activeTab) {
                AppTab.TIMELINE -> {
                    NativeRendererBridge.nativeSetViewMode(NativeRendererBridge.VIEW_MODE_TIMELINE)
                    NativeRendererBridge.nativeSetRenderPaused(false)
                }
                AppTab.FLAMEGRAPH -> {
                    NativeRendererBridge.nativeSetViewMode(NativeRendererBridge.VIEW_MODE_FLAMEGRAPH)
                    NativeRendererBridge.nativeSetRenderPaused(false)
                }
                AppTab.BUG_FINDER, AppTab.SQL_PIVOT, AppTab.AI_ASSISTANT -> {
                    NativeRendererBridge.nativeSetRenderPaused(true)
                }
            }
        }
    }

    BackHandler(enabled = state.isSearchFocused || state.searchQuery.isNotEmpty()) {
        clearFocusAndHideKeyboard()
        viewModel.searchTrace("")
    }

    val openDocLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.OpenDocument(),
    ) { uri -> uri?.let(viewModel::openTraceUri) }

    val createDocLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.CreateDocument("*/*"),
    ) { uri -> uri?.let(viewModel::exportToSafUri) }

    val createTxtDocLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.CreateDocument("text/plain"),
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
            val byteLen = text.toByteArray(Charsets.UTF_8).size.toLong()
            val cm = uiContext.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
            if (cm == null) {
                viewModel.onCopyResult(label, byteLen, succeeded = false, tooLarge = false)
                return@collect
            }
            try {
                cm.setPrimaryClip(ClipData.newPlainText(label, text))
                viewModel.onCopyResult(label, byteLen, succeeded = true, tooLarge = false)
            } catch (_: TransactionTooLargeException) {
                viewModel.onCopyResult(label, byteLen, succeeded = false, tooLarge = true)
            } catch (_: Exception) {
                viewModel.onCopyResult(label, byteLen, succeeded = false, tooLarge = false)
            }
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

    val triggerSave: (ExportFormatSpec, String) -> Unit = remember(
        createDocLauncher,
        createTxtDocLauncher,
        viewModel,
        state.selectedUpid,
        state.traceHandle,
    ) {
        { spec, dataset ->
            val targetUpid = if (spec == ExportFormatSpec.ALL_APPS_BUGS_TXT) {
                -1L
            } else {
                state.selectedUpid ?: -1L
            }
            val filename = viewModel.suggestedExportFileName(spec)
            Log.i(
                "PTBugFinderUI",
                "Save Export clicked: handle=${state.traceHandle} format=${spec.wireName} targetUpid=$targetUpid file=$filename",
            )
            viewModel.setPendingExportRequest(
                PendingExportRequest(
                    format = spec,
                    targetUpid = targetUpid,
                    filename = filename,
                    dataset = dataset,
                ),
            )
            if (spec.mimeType == "text/plain") {
                createTxtDocLauncher.launch(filename)
            } else {
                createDocLauncher.launch(filename)
            }
        }
    }

    val dismissSearch: () -> Unit = remember(clearFocusAndHideKeyboard, viewModel) {
        {
            clearFocusAndHideKeyboard()
            viewModel.searchTrace("")
        }
    }

    val selectSearchHit: (SearchHitUi) -> Unit = remember(clearFocusAndHideKeyboard, viewModel) {
        { hit ->
            clearFocusAndHideKeyboard()
            viewModel.searchTrace("")
            if (hit.kind == "slice") {
                viewModel.jumpToTimeline(hit.tsNs, (hit.durMs * 1_000_000.0).toLong(), hit.id)
            } else {
                viewModel.jumpToTimeline(hit.tsNs, 5_000_000L, null)
            }
        }
    }

    val openAppPicker: () -> Unit = remember(clearFocusAndHideKeyboard, viewModel) {
        {
            clearFocusAndHideKeyboard()
            viewModel.setShowProcessPickerSheet(true)
        }
    }

    val openCommands: () -> Unit = remember(clearFocusAndHideKeyboard, viewModel) {
        {
            clearFocusAndHideKeyboard()
            viewModel.setShowCommandPalette(true)
        }
    }

    val openExport: () -> Unit = remember(clearFocusAndHideKeyboard, viewModel) {
        {
            clearFocusAndHideKeyboard()
            viewModel.setShowCopyExportSheet(true)
        }
    }

    val onCanvasActionDown: () -> Unit = remember(clearFocusAndHideKeyboard) {
        {
            clearFocusAndHideKeyboard()
        }
    }

    val opaqueCoverInteraction = remember { MutableInteractionSource() }

    Box(modifier = Modifier.fillMaxSize()) {
        Scaffold(
            modifier = Modifier.fillMaxSize(),
            containerColor = MaterialTheme.colorScheme.background,
            contentWindowInsets = WindowInsets(0, 0, 0, 0),
            snackbarHost = {
                SnackbarHost(
                    hostState = snackbarHost,
                    modifier = if (isExpanded) Modifier.navigationBarsPadding() else Modifier,
                ) { data ->
                    Snackbar(
                        snackbarData = data,
                        shape = FlatOverlayShape,
                        containerColor = MaterialTheme.colorScheme.surfaceContainerHighest,
                        contentColor = MaterialTheme.colorScheme.onSurface,
                        actionColor = MaterialTheme.colorScheme.primary,
                    )
                }
            },
            topBar = {
                // Strictly constant top bar height (WorkspaceOmnibox only) so loading a trace
                // never shrinks or rebuilds the permanent Vulkan SurfaceView swapchain.
                WorkspaceOmnibox(
                    state = state,
                    onOpenTrace = openTracePicker,
                    onSearchChange = viewModel::searchTrace,
                    onSearchFocusChanged = viewModel::setSearchFocused,
                    onSearchDone = clearFocusAndHideKeyboard,
                    onClearSearch = dismissSearch,
                    onOpenAppPicker = openAppPicker,
                    onOpenCommands = openCommands,
                    onOpenExport = openExport,
                )
            },
            bottomBar = {
                if (!isExpanded) {
                    Surface(
                        color = MaterialTheme.colorScheme.surfaceContainer,
                        tonalElevation = 0.dp,
                        shadowElevation = 0.dp,
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .background(MaterialTheme.colorScheme.surfaceContainer)
                                .navigationBarsPadding(),
                        ) {
                            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                            NavigationBar(
                                containerColor = MaterialTheme.colorScheme.surfaceContainer,
                                tonalElevation = 0.dp,
                                windowInsets = WindowInsets(0, 0, 0, 0),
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
                    }
                }
            },
        ) { innerPadding ->
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(innerPadding),
            ) {
                Row(modifier = Modifier.fillMaxSize()) {
                    if (isExpanded) {
                        NavigationRail(
                            containerColor = MaterialTheme.colorScheme.surfaceContainer,
                            windowInsets = WindowInsets(0, 0, 0, 0),
                            modifier = Modifier
                                .fillMaxHeight()
                                .background(MaterialTheme.colorScheme.surfaceContainer)
                                .navigationBarsPadding(),
                        ) {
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
                        VerticalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                    }

                    val showDetailPane = isExpanded && state.activeTab == AppTab.TIMELINE && hasTrace
                    val surfaceInputLocked = !isCanvasTab ||
                        state.isSearchFocused ||
                        state.showProcessPickerSheet ||
                        state.showCopyExportSheet ||
                        state.showCommandPalette ||
                        (!hasTrace && !state.isLoadingTrace)

                    // Single permanent VulkanTimelineSurfaceView container — NEVER inside an `if`,
                    // NEVER `View.GONE`, NEVER destroyed or recreated across tab switches.
                    Box(
                        modifier = Modifier
                            .weight(if (showDetailPane) 1.4f else 1f)
                            .fillMaxHeight(),
                    ) {
                        val onCanvasTapHitTest: (Float, Float) -> Unit = remember(viewModel) {
                            { x, y ->
                                if (viewModel.state.value.activeTab == AppTab.TIMELINE) {
                                    viewModel.onVulkanHitTest(x, y)
                                }
                            }
                        }
                        VulkanTimelineSurfaceView(
                            modifier = Modifier.fillMaxSize(),
                            inputLocked = surfaceInputLocked,
                            onCanvasActionDown = onCanvasActionDown,
                            onSurfaceReady = viewModel::resubmitCurrentViewport,
                            onTapHitTest = onCanvasTapHitTest,
                            onViewportChanged = viewModel::onViewportGestureMoved,
                            onViewportSizeChanged = viewModel::updateViewportSizePx,
                        )

                        val onAskAiSlice: (com.perfetto.ptbugfinder.ui.SliceDetailUi) -> Unit = remember(viewModel) {
                            { s ->
                                viewModel.startAiAnalysis(
                                    mode = "explain_slice",
                                    sliceId = s.id,
                                    customQuestion = "Explain slice ${s.name} (${s.durMs} ms) and give concrete fixes.",
                                )
                            }
                        }
                        val onCopySelectedAppTxt: () -> Unit = remember(viewModel, uiContext, state.selectedUpid) {
                            {
                                viewModel.copyReport(
                                    context = uiContext,
                                    format = ExportFormatSpec.SELECTED_APP_BUGS_TXT.wireName,
                                    targetUpid = state.selectedUpid,
                                )
                            }
                        }
                        val onExportSelectedAppTxt: () -> Unit = remember(triggerSave) {
                            { triggerSave(ExportFormatSpec.SELECTED_APP_BUGS_TXT, "bugs") }
                        }
                        val onExportAllAppsTxt: () -> Unit = remember(triggerSave) {
                            { triggerSave(ExportFormatSpec.ALL_APPS_BUGS_TXT, "bugs") }
                        }
                        val onShareBugsTxt: () -> Unit = remember(viewModel, uiContext, state.selectedUpid) {
                            {
                                val spec = if (state.selectedUpid != null) {
                                    ExportFormatSpec.SELECTED_APP_BUGS_TXT
                                } else {
                                    ExportFormatSpec.ALL_APPS_BUGS_TXT
                                }
                                viewModel.shareExport(uiContext, spec, "bugs")
                            }
                        }
                        val onJumpToBug: (com.perfetto.ptbugfinder.ui.BugFindingUi) -> Unit = remember(viewModel) {
                            { b -> viewModel.jumpToTimeline(b.tsNs, b.durNs, b.sliceId) }
                        }
                        val onAiDeepFix: (com.perfetto.ptbugfinder.ui.BugFindingUi) -> Unit = remember(viewModel) {
                            { b ->
                                viewModel.startAiAnalysis(
                                    mode = "full_audit",
                                    sliceId = b.sliceId,
                                    customQuestion = "Deep-fix bug: [${b.severity}] ${b.title}. Root cause: ${b.rootCause}",
                                )
                            }
                        }
                        val onApplyFlamePivot: () -> Unit = remember(clearFocusAndHideKeyboard, viewModel) {
                            {
                                clearFocusAndHideKeyboard()
                                viewModel.refreshFlamegraph()
                            }
                        }

                        when (state.activeTab) {
                            AppTab.TIMELINE -> TimelineScreen(
                                state = state,
                                loadProgressFlow = viewModel.loadProgress,
                                isExpanded = isExpanded,
                                onOpenTrace = openTracePicker,
                                onDismissError = viewModel::clearLoadError,
                                onToggleSidebar = viewModel::toggleTrackSidebar,
                                onToggleGutter = viewModel::toggleTrackGutter,
                                onZoomIn = viewModel::zoomIn,
                                onZoomOut = viewModel::zoomOut,
                                onResetZoom = viewModel::resetZoomFitAll,
                                onPrevBug = viewModel::jumpPrevBug,
                                onNextBug = viewModel::jumpNextBug,
                                onToggleJankOnly = viewModel::toggleJankOnly,
                                onTogglePinMain = viewModel::togglePinMainThreads,
                                onCycleClock = viewModel::cycleTimeDisplayMode,
                                onJumpWorstJank = viewModel::jumpToWorstJank,
                                onDismissDetails = viewModel::dismissDetailsDrawer,
                                onSelectProcess = viewModel::selectTargetProcess,
                                onOpenAppPicker = openAppPicker,
                                onToggleAppsOnly = viewModel::setProcessPickerAppsOnly,
                                onAskAiSlice = onAskAiSlice,
                                onCopySlice = viewModel::copySliceContext,
                                modifier = Modifier.fillMaxSize(),
                            )

                            AppTab.FLAMEGRAPH -> FlamegraphInfoScreen(
                                state = state,
                                onSelectSource = viewModel::setFlameSource,
                                onPivotQueryChange = viewModel::setFlamePivotQuery,
                                onApplyPivot = onApplyFlamePivot,
                                onFilterFocusChanged = viewModel::setSearchFocused,
                                modifier = Modifier.fillMaxSize(),
                            )

                            AppTab.BUG_FINDER -> Box(
                                modifier = Modifier
                                    .fillMaxSize()
                                    .background(MaterialTheme.colorScheme.background)
                                    .clickable(
                                        interactionSource = opaqueCoverInteraction,
                                        indication = null,
                                        onClick = onCanvasActionDown,
                                    ),
                            ) {
                                BugFinderScreen(
                                    state = state,
                                    onRescan = viewModel::runBugScan,
                                    onOpenAppPicker = openAppPicker,
                                    onCopySelectedAppTxt = onCopySelectedAppTxt,
                                    onExportSelectedAppTxt = onExportSelectedAppTxt,
                                    onExportAllAppsTxt = onExportAllAppsTxt,
                                    onShareBugsTxt = onShareBugsTxt,
                                    onSeverityFilter = viewModel::setSeverityFilter,
                                    onCategoryFilter = viewModel::setCategoryFilter,
                                    onJumpToBug = onJumpToBug,
                                    onCopyBug = viewModel::copyBugFinding,
                                    onAiDeepFix = onAiDeepFix,
                                    modifier = Modifier.fillMaxSize(),
                                )
                            }

                            AppTab.SQL_PIVOT -> Box(
                                modifier = Modifier
                                    .fillMaxSize()
                                    .background(MaterialTheme.colorScheme.background)
                                    .clickable(
                                        interactionSource = opaqueCoverInteraction,
                                        indication = null,
                                        onClick = onCanvasActionDown,
                                    ),
                            ) {
                                SqlPivotScreen(
                                    state = state,
                                    onSqlChanged = viewModel::setSqlText,
                                    onRunSql = {
                                        clearFocusAndHideKeyboard()
                                        viewModel.runSql()
                                    },
                                    onRunPreset = viewModel::runSqlPreset,
                                    onNlToSql = { q ->
                                        clearFocusAndHideKeyboard()
                                        viewModel.startAiAnalysis(mode = "natural_language_to_sql", customQuestion = q)
                                    },
                                    onPivotGroupChange = viewModel::setPivotGroupBy,
                                    onPivotSortChange = viewModel::setPivotSortBy,
                                    onRunPivot = viewModel::runPivot,
                                    onCopyCsv = { ds -> viewModel.copyGeneratedPayload(uiContext, ExportFormatSpec.CSV, ds) },
                                    onExport = triggerSave,
                                    modifier = Modifier.fillMaxSize(),
                                )
                            }

                            AppTab.AI_ASSISTANT -> Box(
                                modifier = Modifier
                                    .fillMaxSize()
                                    .background(MaterialTheme.colorScheme.background)
                                    .clickable(
                                        interactionSource = opaqueCoverInteraction,
                                        indication = null,
                                        onClick = onCanvasActionDown,
                                    ),
                            ) {
                                AiAssistantScreen(
                                    state = state,
                                    onSelectProvider = viewModel::selectAiProvider,
                                    onUpdateConfig = viewModel::updateProviderConfig,
                                    onDiscoverModels = viewModel::discoverModels,
                                    onModelSearchChange = viewModel::setModelSearchFilter,
                                    onSelectBudget = viewModel::setTokenBudget,
                                    onQuestionChange = viewModel::setAiQuestion,
                                    onRunFullAudit = {
                                        clearFocusAndHideKeyboard()
                                        viewModel.startAiAnalysis(mode = "full_audit")
                                    },
                                    onRunSecondOpinion = {
                                        clearFocusAndHideKeyboard()
                                        viewModel.startAiAnalysis(mode = "second_opinion", useSecondOpinion = true)
                                    },
                                    onCancel = viewModel::cancelAiAnalysis,
                                    onCopyResponse = { viewModel.copyRawText("AI fix", state.aiResponseText) },
                                    onExportReport = { spec -> triggerSave(spec, "bugs") },
                                    onRequestLocalNetworkPermission = {
                                        localNetLauncher.launch(LocalNetworkPermissionHelper.PERMISSION_ACCESS_LOCAL_NETWORK)
                                    },
                                    modifier = Modifier.fillMaxSize(),
                                )
                            }
                        }
                    }

                    if (showDetailPane) {
                        VerticalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                        val onCopySelectedDetail: () -> Unit = remember(viewModel, uiContext, state.selectedUpid) {
                            {
                                viewModel.copyReport(
                                    context = uiContext,
                                    format = ExportFormatSpec.SELECTED_APP_BUGS_TXT.wireName,
                                    targetUpid = state.selectedUpid,
                                )
                            }
                        }
                        val onShareDetail: () -> Unit = remember(viewModel, uiContext, state.selectedUpid) {
                            {
                                val spec = if (state.selectedUpid != null) {
                                    ExportFormatSpec.SELECTED_APP_BUGS_TXT
                                } else {
                                    ExportFormatSpec.ALL_APPS_BUGS_TXT
                                }
                                viewModel.shareExport(uiContext, spec, "bugs")
                            }
                        }
                        val onJumpDetail: (com.perfetto.ptbugfinder.ui.BugFindingUi) -> Unit = remember(viewModel) {
                            { b -> viewModel.jumpToTimeline(b.tsNs, b.durNs, b.sliceId) }
                        }
                        val onAiDetail: (com.perfetto.ptbugfinder.ui.BugFindingUi) -> Unit = remember(viewModel) {
                            { b ->
                                viewModel.startAiAnalysis(
                                    mode = "full_audit",
                                    sliceId = b.sliceId,
                                    customQuestion = "Deep-fix bug: [${b.severity}] ${b.title}. Root cause: ${b.rootCause}",
                                )
                            }
                        }
                        BugFinderScreen(
                            state = state,
                            onRescan = viewModel::runBugScan,
                            onOpenAppPicker = openAppPicker,
                            onCopySelectedAppTxt = onCopySelectedDetail,
                            onExportSelectedAppTxt = { triggerSave(ExportFormatSpec.SELECTED_APP_BUGS_TXT, "bugs") },
                            onExportAllAppsTxt = { triggerSave(ExportFormatSpec.ALL_APPS_BUGS_TXT, "bugs") },
                            onShareBugsTxt = onShareDetail,
                            onSeverityFilter = viewModel::setSeverityFilter,
                            onCategoryFilter = viewModel::setCategoryFilter,
                            onJumpToBug = onJumpDetail,
                            onCopyBug = viewModel::copyBugFinding,
                            onAiDeepFix = onAiDetail,
                            modifier = Modifier.weight(1f).fillMaxHeight(),
                        )
                    }
                }

                // Docked search dropdown overlay: imePadding() applies ONLY here so neither the top bar
                // nor the permanent Vulkan SurfaceView shifts, resizes, or zooms when the keyboard opens.
                if (state.searchResults.isNotEmpty()) {
                    SearchResultsOverlay(
                        results = state.searchResults,
                        onSelectHit = selectSearchHit,
                        onDismiss = dismissSearch,
                        modifier = Modifier
                            .align(Alignment.TopCenter)
                            .fillMaxWidth()
                            .imePadding(),
                    )
                }
            }
        }

        // Flat in-window overlays stay strictly inside MainActivity's window (zero new VRI windows,
        // zero BLASTBufferQueue allocs, zero Adreno HWUI shader compilation stalls).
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
                onCopyAiPrompt = { viewModel.copyGeneratedPayload(uiContext, ExportFormatSpec.AI_PROMPT) },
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
                selectedAppLabel = state.selectedProcess?.primaryLabel,
                hasSelectedApp = state.selectedUpid != null,
                traceHandle = state.traceHandle,
                selectedUpid = state.selectedUpid,
                isExporting = state.isExporting,
                onDismiss = { viewModel.setShowCopyExportSheet(false) },
                onCopy = { spec ->
                    viewModel.copyReport(
                        context = uiContext,
                        format = spec.wireName,
                        targetUpid = if (spec == ExportFormatSpec.ALL_APPS_BUGS_TXT) -1L else state.selectedUpid,
                    )
                },
                onSaveToDevice = { spec -> triggerSave(spec, "bugs") },
                onShare = { ctx, spec -> viewModel.shareExport(ctx, spec) },
            )
        }
    }
}

@Composable
private fun WorkspaceOmnibox(
    state: MainUiState,
    onOpenTrace: () -> Unit,
    onSearchChange: (String) -> Unit,
    onSearchFocusChanged: (Boolean) -> Unit,
    onSearchDone: () -> Unit,
    onClearSearch: () -> Unit,
    onOpenAppPicker: () -> Unit,
    onOpenCommands: () -> Unit,
    onOpenExport: () -> Unit,
) {
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainer,
        tonalElevation = 0.dp,
        shadowElevation = 0.dp,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .background(MaterialTheme.colorScheme.surfaceContainer)
                .statusBarsPadding(),
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(56.dp)
                    .padding(horizontal = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                IconButton(
                    onClick = onOpenTrace,
                    modifier = Modifier.testTag("omnibox_open_trace_button"),
                ) {
                    Icon(Icons.Filled.Add, contentDescription = stringResource(R.string.action_open_trace))
                }

                // Fixed-height non-zooming search input so typing never expands or distorts the top bar.
                Surface(
                    color = MaterialTheme.colorScheme.surfaceContainerHigh,
                    shape = FlatOverlayShape,
                    border = BorderStroke(
                        width = 1.dp,
                        color = if (state.isSearchFocused) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.outlineVariant,
                    ),
                    tonalElevation = 0.dp,
                    shadowElevation = 0.dp,
                    modifier = Modifier
                        .weight(1f)
                        .height(42.dp),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxSize()
                            .padding(start = 10.dp, end = if (state.searchQuery.isNotEmpty()) 0.dp else 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Filled.Search,
                            contentDescription = null,
                            tint = if (state.isSearchFocused) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        Box(
                            modifier = Modifier.weight(1f),
                            contentAlignment = Alignment.CenterStart,
                        ) {
                            if (state.searchQuery.isEmpty()) {
                                Text(
                                    text = stringResource(R.string.search_placeholder),
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                            BasicTextField(
                                value = state.searchQuery,
                                onValueChange = onSearchChange,
                                singleLine = true,
                                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                                keyboardActions = KeyboardActions(onSearch = { onSearchDone() }),
                                textStyle = MaterialTheme.typography.bodyMedium.copy(
                                    color = MaterialTheme.colorScheme.onSurface,
                                ),
                                cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .onFocusChanged { onSearchFocusChanged(it.isFocused) }
                                    .testTag("omnibox_search_input"),
                            )
                        }
                        if (state.searchQuery.isNotEmpty()) {
                            IconButton(
                                onClick = onClearSearch,
                                modifier = Modifier.testTag("omnibox_clear_search_button"),
                            ) {
                                Icon(
                                    imageVector = Icons.Filled.Close,
                                    contentDescription = "Clear search",
                                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }
                    }
                }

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
            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
        }
    }
}

@Composable
private fun SearchResultsOverlay(
    results: List<SearchHitUi>,
    onSelectHit: (SearchHitUi) -> Unit,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainer,
        shape = FlatOverlayShape,
        tonalElevation = 0.dp,
        shadowElevation = 0.dp,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
        modifier = modifier
            .padding(horizontal = 8.dp)
            .testTag("search_results_list"),
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
            LazyColumn(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(max = 260.dp),
            ) {
                items(
                    items = results.take(8),
                    key = { "${it.kind}_${it.id}_${it.tsNs}" },
                    contentType = { "search_hit" },
                ) { hit ->
                    TextButton(
                        onClick = { onSelectHit(hit) },
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 48.dp),
                    ) {
                        Text(
                            text = "[${hit.kind}] ${hit.label} — ${hit.detail}",
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.fillMaxWidth(),
                        )
                    }
                    HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                }
            }
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 8.dp),
                horizontalArrangement = Arrangement.End,
            ) {
                TextButton(
                    onClick = onDismiss,
                    modifier = Modifier.heightIn(min = 48.dp),
                ) {
                    Text(stringResource(R.string.action_close))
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
    val actions = remember(
        onJumpWorstJank,
        onRunBugScan,
        onCycleClock,
        onPinMainThreads,
        onOpenSql,
        onCopyAiPrompt,
    ) {
        listOf(
            "Jump to Worst Jank" to onJumpWorstJank,
            "Run Bug Scan" to onRunBugScan,
            "Toggle Trace / Boot / Wall Time" to onCycleClock,
            "Pin Main Threads" to onPinMainThreads,
            "Open SQL Console" to onOpenSql,
            "Copy AI Fix Prompt" to onCopyAiPrompt,
        )
    }
    val scrimClick = remember { MutableInteractionSource() }
    val consumeClick = remember { MutableInteractionSource() }
    BackHandler(onBack = onDismiss)

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(PtSemanticColors.ModalScrim)
            .clickable(
                interactionSource = scrimClick,
                indication = null,
                onClick = onDismiss,
            )
            .padding(horizontal = 20.dp)
            .testTag("command_palette_dialog"),
        contentAlignment = Alignment.Center,
    ) {
        Surface(
            color = MaterialTheme.colorScheme.surfaceContainer,
            shape = FlatOverlayShape,
            tonalElevation = 0.dp,
            shadowElevation = 0.dp,
            border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
            modifier = Modifier
                .fillMaxWidth()
                .widthIn(max = 520.dp)
                .clickable(
                    interactionSource = consumeClick,
                    indication = null,
                    onClick = {},
                ),
        ) {
            Column(
                modifier = Modifier.padding(20.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Text(
                    text = "Command Palette",
                    style = MaterialTheme.typography.titleLarge,
                    modifier = Modifier.padding(bottom = 8.dp),
                )
                actions.forEach { (label, action) ->
                    TextButton(
                        onClick = {
                            onDismiss()
                            action()
                        },
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 48.dp),
                    ) {
                        Text(label, modifier = Modifier.fillMaxWidth())
                    }
                }
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(top = 8.dp),
                    horizontalArrangement = Arrangement.End,
                ) {
                    TextButton(
                        onClick = onDismiss,
                        modifier = Modifier.heightIn(min = 48.dp),
                    ) {
                        Text(stringResource(R.string.action_close))
                    }
                }
            }
        }
    }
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

private fun isImeVisible(view: View): Boolean {
    return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        view.rootWindowInsets?.isVisible(android.view.WindowInsets.Type.ime()) == true
    } else {
        ViewCompat.getRootWindowInsets(view)?.isVisible(WindowInsetsCompat.Type.ime()) == true
    }
}

