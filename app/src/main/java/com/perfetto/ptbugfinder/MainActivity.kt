package com.perfetto.ptbugfinder

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.graphics.Rect
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.TransactionTooLargeException
import android.util.Log
import android.view.MotionEvent
import android.view.View
import android.view.inputmethod.InputMethodManager
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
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
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.layout.boundsInRoot
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.ComposeView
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
import com.perfetto.ptbugfinder.ui.BugFindingUi
import com.perfetto.ptbugfinder.ui.ExportFormatSpec
import com.perfetto.ptbugfinder.ui.MainViewModel
import com.perfetto.ptbugfinder.ui.PendingExportRequest
import com.perfetto.ptbugfinder.ui.ProcessItem
import com.perfetto.ptbugfinder.ui.SearchHitUi
import com.perfetto.ptbugfinder.ui.SliceDetailUi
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
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlin.math.abs
import kotlin.math.roundToInt

private val FlatOverlayShape = RoundedCornerShape(8.dp)

@Immutable
private data class OmniboxSlice(
    val searchQuery: String,
    val isSearchFocused: Boolean,
)

@Immutable
private data class ProcessPickerSlice(
    val show: Boolean,
    val visibleProcesses: List<ProcessItem>,
    val totalProcessCount: Int,
    val androidAppCount: Int,
    val selectedUpid: Long?,
    val query: String,
    val appsOnly: Boolean,
)

@Immutable
private data class CopyExportSlice(
    val show: Boolean,
    val selectedAppLabel: String?,
    val hasSelectedApp: Boolean,
    val traceHandle: Long,
    val selectedUpid: Long?,
    val isExporting: Boolean,
)

/**
 * Native sibling host placing `VulkanTimelineSurfaceView` (Child 0) directly underneath a
 * transparent `ComposeView` (Child 1) with ZERO Compose `AndroidView` wrapper.
 *
 * Touch events falling inside [canvasInteractiveRect] while [canvasInteractive] is true are
 * dispatched straight to `VulkanTimelineSurfaceView` via in-place coordinate translation,
 * bypassing `AndroidComposeView` completely with zero per-event allocations.
 */
internal class RootCanvasHostLayout(
    context: Context,
    initialLeft: Int = 0,
    initialTop: Int = 0,
    initialWidth: Int = LayoutParams.MATCH_PARENT,
    initialHeight: Int = LayoutParams.MATCH_PARENT,
) : FrameLayout(context) {
    val surfaceView = VulkanTimelineSurfaceView(context)
    val composeView = ComposeView(context).apply {
        setBackgroundColor(android.graphics.Color.TRANSPARENT)
    }

    private val surfaceFrameRect = Rect()
    private val pendingSurfaceFrameRect = Rect()
    private var canvasLeft: Int = 0
    private var canvasTop: Int = 0
    private var canvasRight: Int = 0
    private var canvasBottom: Int = 0
    private var canvasInteractive: Boolean = false
    private var dispatchingToCanvas: Boolean = false

    private val applyPendingFrameRunnable = Runnable {
        applySurfaceFrameLayout(
            pendingSurfaceFrameRect.left,
            pendingSurfaceFrameRect.top,
            pendingSurfaceFrameRect.right,
            pendingSurfaceFrameRect.bottom,
        )
    }

    init {
        setBackgroundColor(android.graphics.Color.TRANSPARENT)
        val initialLp = if (initialWidth > 1 && initialHeight > 1) {
            surfaceFrameRect.set(
                initialLeft,
                initialTop,
                initialLeft + initialWidth,
                initialTop + initialHeight,
            )
            LayoutParams(initialWidth, initialHeight).apply {
                leftMargin = initialLeft
                topMargin = initialTop
            }
        } else {
            LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT)
        }
        addView(surfaceView, initialLp)
        addView(
            composeView,
            LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT),
        )
    }

    fun setCanvasInteractive(interactive: Boolean) {
        if (canvasInteractive == interactive) return
        canvasInteractive = interactive
        surfaceView.setInputLocked(!interactive)
    }

    fun setCanvasInteractiveRect(left: Int, top: Int, right: Int, bottom: Int) {
        if (canvasLeft == left && canvasTop == top && canvasRight == right && canvasBottom == bottom) {
            return
        }
        canvasLeft = left
        canvasTop = top
        canvasRight = right
        canvasBottom = bottom
    }

    fun updateSurfaceFrame(left: Int, top: Int, right: Int, bottom: Int) {
        val w = right - left
        val h = bottom - top
        if (w <= 1 || h <= 1) return
        if (!surfaceFrameRect.isEmpty &&
            abs(left - surfaceFrameRect.left) <= 4 &&
            abs(top - surfaceFrameRect.top) <= 4 &&
            abs(right - surfaceFrameRect.right) <= 4 &&
            abs(bottom - surfaceFrameRect.bottom) <= 4
        ) {
            return
        }
        surfaceFrameRect.set(left, top, right, bottom)
        pendingSurfaceFrameRect.set(left, top, right, bottom)
        if (isInLayout) {
            removeCallbacks(applyPendingFrameRunnable)
            post(applyPendingFrameRunnable)
        } else {
            applySurfaceFrameLayout(left, top, right, bottom)
        }
    }

    private fun applySurfaceFrameLayout(left: Int, top: Int, right: Int, bottom: Int) {
        val w = right - left
        val h = bottom - top
        if (w <= 1 || h <= 1) return
        val lp = (surfaceView.layoutParams as? LayoutParams)
            ?: LayoutParams(w, h)
        if (lp.leftMargin == left && lp.topMargin == top && lp.width == w && lp.height == h) {
            return
        }
        lp.width = w
        lp.height = h
        lp.leftMargin = left
        lp.topMargin = top
        surfaceView.layoutParams = lp
    }

    override fun dispatchTouchEvent(ev: MotionEvent): Boolean {
        val action = ev.actionMasked
        if (action == MotionEvent.ACTION_DOWN) {
            val x = ev.x.toInt()
            val y = ev.y.toInt()
            dispatchingToCanvas = canvasInteractive &&
                canvasRight > canvasLeft &&
                canvasBottom > canvasTop &&
                x >= canvasLeft && x < canvasRight &&
                y >= canvasTop && y < canvasBottom
        }
        if (dispatchingToCanvas) {
            val ox = -surfaceView.left.toFloat()
            val oy = -surfaceView.top.toFloat()
            ev.offsetLocation(ox, oy)
            val handled = surfaceView.dispatchTouchEvent(ev)
            ev.offsetLocation(-ox, -oy)
            if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL) {
                dispatchingToCanvas = false
            }
            return handled
        }
        return super.dispatchTouchEvent(ev)
    }
}

class MainActivity : ComponentActivity() {

    private val viewModel: MainViewModel by viewModels {
        MainViewModel.provideFactory(application)
    }

    private lateinit var rootHost: RootCanvasHostLayout

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState != null) {
            val savedOrdinal = savedInstanceState.getInt(KEY_ACTIVE_TAB, AppTab.TIMELINE.ordinal)
            AppTab.entries.getOrNull(savedOrdinal)?.let { tab ->
                viewModel.restoreSavedTab(tab)
            }
        }
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
        )
        WindowCompat.getInsetsController(window, window.decorView).apply {
            isAppearanceLightStatusBars = false
            isAppearanceLightNavigationBars = false
        }
        // Capture Activity UI density on main, then initialize Vulkan renderer off Dispatchers.Main
        // using the background-resolved cacheDir path (zero main-thread D-state VFS stall).
        if (NativeRendererBridge.isLoaded) {
            val density = resources.displayMetrics.density.coerceIn(1f, 6f)
            PTBugFinderApp.appScope.launch {
                val cachePath = PTBugFinderApp.cacheDirPathReady.await()
                if (cachePath.isNotEmpty()) {
                    NativeRendererBridge.nativeInit(cachePath, density)
                }
            }
        }
        handleIncomingIntent(intent)

        val (initLeft, initTop, initW, initH) = computeInitialCanvasBounds()
        rootHost = RootCanvasHostLayout(
            context = this,
            initialLeft = initLeft,
            initialTop = initTop,
            initialWidth = initW,
            initialHeight = initH,
        ).apply {
            surfaceView.onSurfaceReady = viewModel::resubmitCurrentViewport
            surfaceView.onViewportChanged = viewModel::onViewportGestureMoved
            surfaceView.onViewportSizeChanged = viewModel::updateViewportSizePx
            surfaceView.onTapHitTest = { x, y ->
                if (viewModel.state.value.activeTab == AppTab.TIMELINE) {
                    viewModel.onVulkanHitTest(x, y)
                }
            }
        }
        setContentView(rootHost)
        rootHost.composeView.setContent {
            PTBugFinderTheme {
                PTBugFinderWorkspace(viewModel = viewModel, rootHost = rootHost)
            }
        }
    }

    private fun computeInitialCanvasBounds(): IntArray {
        val density = resources.displayMetrics.density
        val dividerPx = (1f * density).roundToInt().coerceAtLeast(1)
        val topBarPx = (56f * density).roundToInt() + dividerPx
        val isExpanded = resources.configuration.screenWidthDp >= 600
        val bottomBarPx = if (isExpanded) 0 else (80f * density).roundToInt() + dividerPx
        val leftRailPx = if (isExpanded) (80f * density).roundToInt() + dividerPx else 0

        val totalW: Int
        val totalH: Int
        val statusTopPx: Int
        val navBottomPx: Int
        val sysRightPx: Int
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val metrics = windowManager.currentWindowMetrics
            totalW = metrics.bounds.width()
            totalH = metrics.bounds.height()
            val insets = metrics.windowInsets.getInsetsIgnoringVisibility(
                android.view.WindowInsets.Type.statusBars() or
                    android.view.WindowInsets.Type.navigationBars() or
                    android.view.WindowInsets.Type.displayCutout(),
            )
            statusTopPx = insets.top
            navBottomPx = insets.bottom
            sysRightPx = insets.right
        } else {
            totalW = resources.displayMetrics.widthPixels
            totalH = resources.displayMetrics.heightPixels
            statusTopPx = lookupSystemDimenPx("status_bar_height")
            navBottomPx = lookupSystemDimenPx("navigation_bar_height")
            sysRightPx = 0
        }

        val left = leftRailPx
        val top = statusTopPx + topBarPx
        val width = (totalW - left - sysRightPx).coerceAtLeast(0)
        val height = (totalH - top - bottomBarPx - navBottomPx).coerceAtLeast(0)
        return intArrayOf(left, top, width, height)
    }

    private fun lookupSystemDimenPx(name: String): Int {
        val resId = resources.getIdentifier(name, "dimen", "android")
        return if (resId > 0) resources.getDimensionPixelSize(resId) else 0
    }

    override fun onResume() {
        super.onResume()
        val snap = viewModel.state.value
        val tab = snap.activeTab
        if (NativeRendererBridge.isLoaded) {
            val isCanvasUncovered = (tab == AppTab.TIMELINE || tab == AppTab.FLAMEGRAPH) &&
                !snap.showProcessPickerSheet &&
                !snap.showCopyExportSheet &&
                !snap.showCommandPalette
            NativeRendererBridge.nativeSetViewMode(
                if (tab == AppTab.FLAMEGRAPH) {
                    NativeRendererBridge.VIEW_MODE_FLAMEGRAPH
                } else {
                    NativeRendererBridge.VIEW_MODE_TIMELINE
                },
            )
            NativeRendererBridge.nativeSetRenderPaused(!isCanvasUncovered)
        }
    }

    override fun onPause() {
        val searchFocused = viewModel.state.value.isSearchFocused
        val focused = currentFocus
        if (focused != null && (searchFocused || isImeVisible(window.decorView))) {
            focused.clearFocus()
            if (searchFocused) {
                viewModel.setSearchFocused(false)
            }
            val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
            imm?.hideSoftInputFromWindow(focused.windowToken, 0)
        }
        if (NativeRendererBridge.isLoaded) {
            NativeRendererBridge.nativeSetRenderPaused(true)
        }
        super.onPause()
    }

    override fun onStop() {
        // Strictly lock-free: zero I/O, zero SharedPreferences, zero KeyStore, zero locks.
        if (NativeRendererBridge.isLoaded) {
            NativeRendererBridge.nativeSetRenderPaused(true)
        }
        super.onStop()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        // Primitive scalars only — zero heavy serialization or disk I/O during activityStop.
        val snap = viewModel.state.value
        outState.putInt(KEY_ACTIVE_TAB, snap.activeTab.ordinal)
        outState.putLong(KEY_SELECTED_UPID, snap.selectedUpid ?: -1L)
        super.onSaveInstanceState(outState)
    }

    override fun onDestroy() {
        if (::rootHost.isInitialized) {
            rootHost.surfaceView.stopFlingPoll()
            if (isFinishing) {
                rootHost.surfaceView.release()
            }
        }
        if (NativeRendererBridge.isLoaded) {
            NativeRendererBridge.nativeSetRenderPaused(true)
            if (isFinishing) {
                NativeRendererBridge.nativeDestroy()
            }
        }
        super.onDestroy()
    }

    companion object {
        private const val KEY_ACTIVE_TAB = "ptbf_active_tab"
        private const val KEY_SELECTED_UPID = "ptbf_selected_upid"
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
private fun PTBugFinderWorkspace(
    viewModel: MainViewModel,
    rootHost: RootCanvasHostLayout,
) {
    val snackbarHost = remember { SnackbarHostState() }
    val uiContext = LocalContext.current
    val rootView = LocalView.current
    val focusManager = LocalFocusManager.current
    val keyboardController = LocalSoftwareKeyboardController.current
    // Zero-overhead sw>=600dp check avoids WindowExtensionsImpl / UiContextUtils warnings on Android 17.
    val isExpanded = LocalConfiguration.current.screenWidthDp >= 600

    // Strictly guard IME hide behind active text input focus to eliminate 26+ ImeTracker:onRequestHide IPCs.
    val clearFocusAndHideKeyboard: () -> Unit = remember(focusManager, keyboardController, viewModel, rootView) {
        {
            if (viewModel.state.value.isSearchFocused) {
                focusManager.clearFocus(force = true)
                viewModel.setSearchFocused(false)
                if (isImeVisible(rootView)) {
                    keyboardController?.hide()
                }
            }
        }
    }

    val clearFocusOnTabExit: () -> Unit = remember(focusManager, keyboardController, viewModel, rootView) {
        {
            val searchFocused = viewModel.state.value.isSearchFocused
            if (searchFocused) {
                focusManager.clearFocus(force = true)
                viewModel.setSearchFocused(false)
            } else {
                focusManager.clearFocus(force = false)
            }
            if (searchFocused && isImeVisible(rootView)) {
                keyboardController?.hide()
            }
        }
    }

    DisposableEffect(clearFocusAndHideKeyboard) {
        onDispose {
            clearFocusAndHideKeyboard()
        }
    }

    // Observe activeTab narrowly at root solely for mode sync & back-handler wiring.
    val activeTabFlow = remember(viewModel) {
        viewModel.state.map { it.activeTab }.distinctUntilChanged()
    }
    val activeTab by activeTabFlow.collectAsStateWithLifecycle(initialValue = viewModel.state.value.activeTab)

    val isCanvasUncoveredFlow = remember(viewModel) {
        viewModel.state.map { s ->
            val isCanvasTab = s.activeTab == AppTab.TIMELINE || s.activeTab == AppTab.FLAMEGRAPH
            isCanvasTab &&
                !s.showProcessPickerSheet &&
                !s.showCopyExportSheet &&
                !s.showCommandPalette
        }.distinctUntilChanged()
    }
    val isCanvasUncovered by isCanvasUncoveredFlow.collectAsStateWithLifecycle(
        initialValue = viewModel.state.value.let { s ->
            val isCanvasTab = s.activeTab == AppTab.TIMELINE || s.activeTab == AppTab.FLAMEGRAPH
            isCanvasTab &&
                !s.showProcessPickerSheet &&
                !s.showCopyExportSheet &&
                !s.showCommandPalette
        },
    )
    LaunchedEffect(isCanvasUncovered, activeTab) {
        if (NativeRendererBridge.isLoaded) {
            if (isCanvasUncovered) {
                NativeRendererBridge.nativeSetViewMode(
                    if (activeTab == AppTab.FLAMEGRAPH) {
                        NativeRendererBridge.VIEW_MODE_FLAMEGRAPH
                    } else {
                        NativeRendererBridge.VIEW_MODE_TIMELINE
                    },
                )
                NativeRendererBridge.nativeSetRenderPaused(false)
            } else {
                NativeRendererBridge.nativeSetRenderPaused(true)
            }
        }
    }

    val previousTabRef = remember { arrayOfNulls<AppTab>(1) }
    LaunchedEffect(activeTab) {
        val prev = previousTabRef[0]
        if (prev != null && prev != activeTab) {
            if (prev == AppTab.SQL_PIVOT || prev == AppTab.AI_ASSISTANT) {
                clearFocusOnTabExit()
                if (isImeVisible(rootView)) {
                    keyboardController?.hide()
                }
            } else {
                clearFocusAndHideKeyboard()
            }
        }
        previousTabRef[0] = activeTab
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

    // Use */* so Android SAF never grays out .perfetto-trace / .pftrace files.
    val openTracePicker: () -> Unit = remember(openDocLauncher) {
        { openDocLauncher.launch(arrayOf("*/*")) }
    }

    val triggerSave: (ExportFormatSpec, String) -> Unit = remember(
        createDocLauncher,
        createTxtDocLauncher,
        viewModel,
    ) {
        { spec, dataset ->
            val snap = viewModel.state.value
            val targetUpid = if (spec == ExportFormatSpec.ALL_APPS_BUGS_TXT) {
                -1L
            } else {
                snap.selectedUpid ?: -1L
            }
            val filename = viewModel.suggestedExportFileName(spec)
            Log.i(
                "PTBugFinderUI",
                "Save Export clicked: handle=${snap.traceHandle} format=${spec.wireName} targetUpid=$targetUpid file=$filename",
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

    val onCopySelectedAppTxt: () -> Unit = remember(viewModel, uiContext) {
        {
            val upid = viewModel.state.value.selectedUpid
            viewModel.copyReport(
                context = uiContext,
                format = ExportFormatSpec.SELECTED_APP_BUGS_TXT.wireName,
                targetUpid = upid,
            )
        }
    }
    val onExportSelectedAppTxt: () -> Unit = remember(triggerSave) {
        { triggerSave(ExportFormatSpec.SELECTED_APP_BUGS_TXT, "bugs") }
    }
    val onExportAllAppsTxt: () -> Unit = remember(triggerSave) {
        { triggerSave(ExportFormatSpec.ALL_APPS_BUGS_TXT, "bugs") }
    }
    val onShareBugsTxt: () -> Unit = remember(viewModel, uiContext) {
        {
            val upid = viewModel.state.value.selectedUpid
            val spec = if (upid != null) {
                ExportFormatSpec.SELECTED_APP_BUGS_TXT
            } else {
                ExportFormatSpec.ALL_APPS_BUGS_TXT
            }
            viewModel.shareExport(uiContext, spec, "bugs")
        }
    }
    val onJumpToBug: (BugFindingUi) -> Unit = remember(viewModel) {
        { b -> viewModel.jumpToTimeline(b.tsNs, b.durNs, b.sliceId) }
    }
    val onAiDeepFix: (BugFindingUi) -> Unit = remember(viewModel) {
        { b ->
            viewModel.startAiAnalysis(
                mode = "full_audit",
                sliceId = b.sliceId,
                customQuestion = "Deep-fix bug: [${b.severity}] ${b.title}. Root cause: ${b.rootCause}",
            )
        }
    }
    val onAskAiSlice: (SliceDetailUi) -> Unit = remember(viewModel) {
        { s ->
            viewModel.startAiAnalysis(
                mode = "explain_slice",
                sliceId = s.id,
                customQuestion = "Explain slice ${s.name} (${s.durMs} ms) and give concrete fixes.",
            )
        }
    }
    val onApplyFlamePivot: () -> Unit = remember(clearFocusAndHideKeyboard, viewModel) {
        {
            clearFocusAndHideKeyboard()
            viewModel.refreshFlamegraph()
        }
    }
    val onRequestLocalNet: () -> Unit = remember(localNetLauncher) {
        { localNetLauncher.launch(LocalNetworkPermissionHelper.PERMISSION_ACCESS_LOCAL_NETWORK) }
    }

    val opaqueCoverInteraction = remember { MutableInteractionSource() }

    DisposableEffect(rootHost, onCanvasActionDown) {
        rootHost.surfaceView.onCanvasActionDown = onCanvasActionDown
        onDispose {
            rootHost.surfaceView.onCanvasActionDown = {}
        }
    }

    val canvasInteractiveFlow = remember(viewModel) {
        viewModel.state.map { s ->
            val isCanvasTab = s.activeTab == AppTab.TIMELINE || s.activeTab == AppTab.FLAMEGRAPH
            val hasTrace = s.summary != null
            isCanvasTab &&
                !s.isSearchFocused &&
                !s.showProcessPickerSheet &&
                !s.showCopyExportSheet &&
                !s.showCommandPalette &&
                (hasTrace || s.isLoadingTrace)
        }.distinctUntilChanged()
    }
    val canvasInteractive by canvasInteractiveFlow.collectAsStateWithLifecycle(initialValue = false)
    LaunchedEffect(rootHost, canvasInteractive) {
        rootHost.setCanvasInteractive(canvasInteractive)
    }

    val isTransparentCanvasTab = activeTab == AppTab.TIMELINE || activeTab == AppTab.FLAMEGRAPH

    SnackbarStatusEffect(viewModel = viewModel, snackbarHost = snackbarHost)
    SearchBackHandler(viewModel = viewModel, onDismissSearch = dismissSearch)

    Box(modifier = Modifier.fillMaxSize()) {
        Scaffold(
            modifier = Modifier.fillMaxSize(),
            containerColor = if (isTransparentCanvasTab) Color.Transparent else MaterialTheme.colorScheme.background,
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
                WorkspaceOmniboxHost(
                    viewModel = viewModel,
                    onOpenTrace = openTracePicker,
                    onSearchDone = clearFocusAndHideKeyboard,
                    onClearSearch = dismissSearch,
                    onOpenAppPicker = openAppPicker,
                    onOpenCommands = openCommands,
                    onOpenExport = openExport,
                )
            },
            bottomBar = {
                if (!isExpanded) {
                    WorkspaceBottomBar(
                        activeTab = activeTab,
                        onSelectTab = viewModel::selectTab,
                    )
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
                        WorkspaceNavRail(
                            activeTab = activeTab,
                            onSelectTab = viewModel::selectTab,
                        )
                        VerticalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                    }

                    val hasTraceFlow = remember(viewModel) {
                        viewModel.state.map { it.summary != null }.distinctUntilChanged()
                    }
                    val hasTrace by hasTraceFlow.collectAsStateWithLifecycle(
                        initialValue = viewModel.state.value.summary != null,
                    )
                    val showDetailPane = isExpanded && activeTab == AppTab.TIMELINE && hasTrace

                    // Transparent viewport pane: aligns the native VulkanTimelineSurfaceView sibling
                    // mounted underneath ComposeView in RootCanvasHostLayout (zero AndroidView).
                    Box(
                        modifier = Modifier
                            .weight(if (showDetailPane) 1.4f else 1f)
                            .fillMaxHeight()
                            .onGloballyPositioned { coords ->
                                val b = coords.boundsInRoot()
                                rootHost.updateSurfaceFrame(
                                    b.left.toInt(),
                                    b.top.toInt(),
                                    b.right.toInt(),
                                    b.bottom.toInt(),
                                )
                            },
                    ) {
                        ActiveTabOverlayHost(
                            activeTab = activeTab,
                            viewModel = viewModel,
                            isExpanded = isExpanded,
                            uiContext = uiContext,
                            opaqueCoverInteraction = opaqueCoverInteraction,
                            onOpenTrace = openTracePicker,
                            onOpenAppPicker = openAppPicker,
                            onCanvasActionDown = onCanvasActionDown,
                            onCanvasRectChanged = rootHost::setCanvasInteractiveRect,
                            onClearFocusAndHideKeyboard = clearFocusAndHideKeyboard,
                            onTriggerSave = triggerSave,
                            onCopySelectedAppTxt = onCopySelectedAppTxt,
                            onExportSelectedAppTxt = onExportSelectedAppTxt,
                            onExportAllAppsTxt = onExportAllAppsTxt,
                            onShareBugsTxt = onShareBugsTxt,
                            onJumpToBug = onJumpToBug,
                            onAiDeepFix = onAiDeepFix,
                            onAskAiSlice = onAskAiSlice,
                            onApplyFlamePivot = onApplyFlamePivot,
                            onRequestLocalNetworkPermission = onRequestLocalNet,
                        )
                    }

                    if (showDetailPane) {
                        VerticalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                        BugFinderTabHost(
                            viewModel = viewModel,
                            onOpenAppPicker = openAppPicker,
                            onCopySelectedAppTxt = onCopySelectedAppTxt,
                            onExportSelectedAppTxt = onExportSelectedAppTxt,
                            onExportAllAppsTxt = onExportAllAppsTxt,
                            onShareBugsTxt = onShareBugsTxt,
                            onJumpToBug = onJumpToBug,
                            onAiDeepFix = onAiDeepFix,
                            modifier = Modifier.weight(1f).fillMaxHeight(),
                        )
                    }
                }

                // Docked search dropdown overlay: imePadding() applies ONLY here so neither the top bar
                // nor the permanent Vulkan SurfaceView shifts, resizes, or zooms when the keyboard opens.
                SearchResultsHost(
                    viewModel = viewModel,
                    onSelectHit = selectSearchHit,
                    onDismiss = dismissSearch,
                    modifier = Modifier
                        .align(Alignment.TopCenter)
                        .fillMaxWidth()
                        .imePadding(),
                )
            }
        }

        // Flat in-window overlays stay strictly inside MainActivity's window (zero new VRI windows,
        // zero BLASTBufferQueue allocs, zero Adreno HWUI shader compilation stalls).
        CommandPaletteHost(viewModel = viewModel, uiContext = uiContext)
        ProcessPickerHost(viewModel = viewModel)
        CopyExportHost(
            viewModel = viewModel,
            uiContext = uiContext,
            onSaveToDevice = { spec -> triggerSave(spec, "bugs") },
        )
    }
}

@Composable
private fun SnackbarStatusEffect(
    viewModel: MainViewModel,
    snackbarHost: SnackbarHostState,
) {
    val statusFlow = remember(viewModel) {
        viewModel.state.map { it.statusMessage }.distinctUntilChanged()
    }
    val statusMessage by statusFlow.collectAsStateWithLifecycle(
        initialValue = viewModel.state.value.statusMessage,
    )
    LaunchedEffect(statusMessage) {
        val msg = statusMessage ?: return@LaunchedEffect
        snackbarHost.showSnackbar(msg)
        viewModel.clearStatusMessage()
    }
}

@Composable
private fun SearchBackHandler(
    viewModel: MainViewModel,
    onDismissSearch: () -> Unit,
) {
    val enabledFlow = remember(viewModel) {
        viewModel.state.map { it.isSearchFocused || it.searchQuery.isNotEmpty() }.distinctUntilChanged()
    }
    val enabled by enabledFlow.collectAsStateWithLifecycle(
        initialValue = viewModel.state.value.let { it.isSearchFocused || it.searchQuery.isNotEmpty() },
    )
    BackHandler(enabled = enabled, onBack = onDismissSearch)
}

@Composable
private fun WorkspaceOmniboxHost(
    viewModel: MainViewModel,
    onOpenTrace: () -> Unit,
    onSearchDone: () -> Unit,
    onClearSearch: () -> Unit,
    onOpenAppPicker: () -> Unit,
    onOpenCommands: () -> Unit,
    onOpenExport: () -> Unit,
) {
    val sliceFlow = remember(viewModel) {
        viewModel.state.map { OmniboxSlice(it.searchQuery, it.isSearchFocused) }.distinctUntilChanged()
    }
    val slice by sliceFlow.collectAsStateWithLifecycle(
        initialValue = viewModel.state.value.let { OmniboxSlice(it.searchQuery, it.isSearchFocused) },
    )
    WorkspaceOmnibox(
        searchQuery = slice.searchQuery,
        isSearchFocused = slice.isSearchFocused,
        onOpenTrace = onOpenTrace,
        onSearchChange = viewModel::searchTrace,
        onSearchFocusChanged = viewModel::setSearchFocused,
        onSearchDone = onSearchDone,
        onClearSearch = onClearSearch,
        onOpenAppPicker = onOpenAppPicker,
        onOpenCommands = onOpenCommands,
        onOpenExport = onOpenExport,
    )
}

@Composable
private fun WorkspaceBottomBar(
    activeTab: AppTab,
    onSelectTab: (AppTab) -> Unit,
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
                        selected = activeTab == tab,
                        onClick = { onSelectTab(tab) },
                        icon = { TabIcon(tab) },
                        label = { Text(tab.label, maxLines = 1) },
                        modifier = Modifier.testTag("nav_tab_${tab.name.lowercase()}"),
                    )
                }
            }
        }
    }
}

@Composable
private fun WorkspaceNavRail(
    activeTab: AppTab,
    onSelectTab: (AppTab) -> Unit,
) {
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
                selected = activeTab == tab,
                onClick = { onSelectTab(tab) },
                icon = { TabIcon(tab) },
                label = { Text(tab.label, maxLines = 1) },
                modifier = Modifier.testTag("rail_tab_${tab.name.lowercase()}"),
            )
        }
    }
}

@Composable
private fun ActiveTabOverlayHost(
    activeTab: AppTab,
    viewModel: MainViewModel,
    isExpanded: Boolean,
    uiContext: Context,
    opaqueCoverInteraction: MutableInteractionSource,
    onOpenTrace: () -> Unit,
    onOpenAppPicker: () -> Unit,
    onCanvasActionDown: () -> Unit,
    onCanvasRectChanged: (left: Int, top: Int, right: Int, bottom: Int) -> Unit,
    onClearFocusAndHideKeyboard: () -> Unit,
    onTriggerSave: (ExportFormatSpec, String) -> Unit,
    onCopySelectedAppTxt: () -> Unit,
    onExportSelectedAppTxt: () -> Unit,
    onExportAllAppsTxt: () -> Unit,
    onShareBugsTxt: () -> Unit,
    onJumpToBug: (BugFindingUi) -> Unit,
    onAiDeepFix: (BugFindingUi) -> Unit,
    onAskAiSlice: (SliceDetailUi) -> Unit,
    onApplyFlamePivot: () -> Unit,
    onRequestLocalNetworkPermission: () -> Unit,
) {
    when (activeTab) {
        AppTab.TIMELINE -> {
            val state by viewModel.state.collectAsStateWithLifecycle()
            TimelineScreen(
                state = state,
                loadProgressFlow = viewModel.loadProgress,
                isExpanded = isExpanded,
                onOpenTrace = onOpenTrace,
                onDismissError = viewModel::clearLoadError,
                onToggleSidebar = viewModel::toggleTrackSidebar,
                onToggleGutter = viewModel::toggleTrackGutter,
                onToggleHideEmptyTracks = viewModel::toggleHideEmptyTracks,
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
                onOpenAppPicker = onOpenAppPicker,
                onToggleAppsOnly = viewModel::setProcessPickerAppsOnly,
                onAskAiSlice = onAskAiSlice,
                onCopySlice = viewModel::copySliceContext,
                onCanvasRectChanged = onCanvasRectChanged,
                modifier = Modifier.fillMaxSize(),
            )
        }

        AppTab.FLAMEGRAPH -> {
            val state by viewModel.state.collectAsStateWithLifecycle()
            FlamegraphInfoScreen(
                state = state,
                onSelectSource = viewModel::setFlameSource,
                onPivotQueryChange = viewModel::setFlamePivotQuery,
                onApplyPivot = onApplyFlamePivot,
                onFilterFocusChanged = viewModel::setSearchFocused,
                onCanvasRectChanged = onCanvasRectChanged,
                modifier = Modifier.fillMaxSize(),
            )
        }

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
            BugFinderTabHost(
                viewModel = viewModel,
                onOpenAppPicker = onOpenAppPicker,
                onCopySelectedAppTxt = onCopySelectedAppTxt,
                onExportSelectedAppTxt = onExportSelectedAppTxt,
                onExportAllAppsTxt = onExportAllAppsTxt,
                onShareBugsTxt = onShareBugsTxt,
                onJumpToBug = onJumpToBug,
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
            val state by viewModel.state.collectAsStateWithLifecycle()
            SqlPivotScreen(
                state = state,
                onSqlChanged = viewModel::setSqlText,
                onRunSql = {
                    onClearFocusAndHideKeyboard()
                    viewModel.runSql()
                },
                onRunPreset = viewModel::runSqlPreset,
                onNlToSql = { q ->
                    onClearFocusAndHideKeyboard()
                    viewModel.startAiAnalysis(mode = "natural_language_to_sql", customQuestion = q)
                },
                onPivotGroupChange = viewModel::setPivotGroupBy,
                onPivotSortChange = viewModel::setPivotSortBy,
                onRunPivot = viewModel::runPivot,
                onCopyCsv = { ds -> viewModel.copyGeneratedPayload(uiContext, ExportFormatSpec.CSV, ds) },
                onExport = onTriggerSave,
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
            val state by viewModel.state.collectAsStateWithLifecycle()
            AiAssistantScreen(
                state = state,
                onSelectProvider = viewModel::selectAiProvider,
                onUpdateConfig = viewModel::updateProviderConfig,
                onDiscoverModels = viewModel::discoverModels,
                onModelSearchChange = viewModel::setModelSearchFilter,
                onSelectBudget = viewModel::setTokenBudget,
                onQuestionChange = viewModel::setAiQuestion,
                onRunFullAudit = {
                    onClearFocusAndHideKeyboard()
                    viewModel.startAiAnalysis(mode = "full_audit")
                },
                onRunSecondOpinion = {
                    onClearFocusAndHideKeyboard()
                    viewModel.startAiAnalysis(mode = "second_opinion", useSecondOpinion = true)
                },
                onCancel = viewModel::cancelAiAnalysis,
                onCopyResponse = { viewModel.copyRawText("AI fix", viewModel.state.value.aiResponseText) },
                onExportReport = { spec -> onTriggerSave(spec, "bugs") },
                onRequestLocalNetworkPermission = onRequestLocalNetworkPermission,
                modifier = Modifier.fillMaxSize(),
            )
        }
    }
}

@Composable
private fun BugFinderTabHost(
    viewModel: MainViewModel,
    onOpenAppPicker: () -> Unit,
    onCopySelectedAppTxt: () -> Unit,
    onExportSelectedAppTxt: () -> Unit,
    onExportAllAppsTxt: () -> Unit,
    onShareBugsTxt: () -> Unit,
    onJumpToBug: (BugFindingUi) -> Unit,
    onAiDeepFix: (BugFindingUi) -> Unit,
    modifier: Modifier = Modifier,
) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    BugFinderScreen(
        state = state,
        onRescan = viewModel::runBugScan,
        onOpenAppPicker = onOpenAppPicker,
        onCopySelectedAppTxt = onCopySelectedAppTxt,
        onExportSelectedAppTxt = onExportSelectedAppTxt,
        onExportAllAppsTxt = onExportAllAppsTxt,
        onShareBugsTxt = onShareBugsTxt,
        onSeverityFilter = viewModel::setSeverityFilter,
        onCategoryFilter = viewModel::setCategoryFilter,
        onJumpToBug = onJumpToBug,
        onCopyBug = viewModel::copyBugFinding,
        onAiDeepFix = onAiDeepFix,
        modifier = modifier,
    )
}

@Composable
private fun SearchResultsHost(
    viewModel: MainViewModel,
    onSelectHit: (SearchHitUi) -> Unit,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val resultsFlow = remember(viewModel) {
        viewModel.state.map { it.searchResults }.distinctUntilChanged()
    }
    val results by resultsFlow.collectAsStateWithLifecycle(initialValue = emptyList())
    if (results.isNotEmpty()) {
        SearchResultsOverlay(
            results = results,
            onSelectHit = onSelectHit,
            onDismiss = onDismiss,
            modifier = modifier,
        )
    }
}

@Composable
private fun CommandPaletteHost(
    viewModel: MainViewModel,
    uiContext: Context,
) {
    val showFlow = remember(viewModel) {
        viewModel.state.map { it.showCommandPalette }.distinctUntilChanged()
    }
    val show by showFlow.collectAsStateWithLifecycle(initialValue = false)
    if (show) {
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
}

@Composable
private fun ProcessPickerHost(
    viewModel: MainViewModel,
) {
    val sliceFlow = remember(viewModel) {
        viewModel.state.map {
            ProcessPickerSlice(
                show = it.showProcessPickerSheet,
                visibleProcesses = it.visibleProcesses.items,
                totalProcessCount = it.allProcessesCount,
                androidAppCount = it.androidAppCount,
                selectedUpid = it.selectedUpid,
                query = it.processPickerQuery,
                appsOnly = it.processPickerAppsOnly,
            )
        }.distinctUntilChanged()
    }
    val slice by sliceFlow.collectAsStateWithLifecycle(
        initialValue = ProcessPickerSlice(false, emptyList(), 0, 0, null, "", true),
    )
    if (slice.show) {
        AndroidAppPickerSheet(
            visibleProcesses = slice.visibleProcesses,
            totalProcessCount = slice.totalProcessCount,
            androidAppCount = slice.androidAppCount,
            selectedUpid = slice.selectedUpid,
            query = slice.query,
            appsOnly = slice.appsOnly,
            onQueryChange = viewModel::setProcessPickerQuery,
            onToggleAppsOnly = viewModel::setProcessPickerAppsOnly,
            onSelectProcess = viewModel::selectTargetProcess,
            onDismiss = { viewModel.setShowProcessPickerSheet(false) },
        )
    }
}

@Composable
private fun CopyExportHost(
    viewModel: MainViewModel,
    uiContext: Context,
    onSaveToDevice: (ExportFormatSpec) -> Unit,
) {
    val sliceFlow = remember(viewModel) {
        viewModel.state.map {
            CopyExportSlice(
                show = it.showCopyExportSheet,
                selectedAppLabel = it.selectedProcess?.primaryLabel,
                hasSelectedApp = it.selectedUpid != null,
                traceHandle = it.traceHandle,
                selectedUpid = it.selectedUpid,
                isExporting = it.isExporting,
            )
        }.distinctUntilChanged()
    }
    val slice by sliceFlow.collectAsStateWithLifecycle(
        initialValue = CopyExportSlice(false, null, false, -1L, null, false),
    )
    if (slice.show) {
        CopyExportBottomSheet(
            selectedAppLabel = slice.selectedAppLabel,
            hasSelectedApp = slice.hasSelectedApp,
            traceHandle = slice.traceHandle,
            selectedUpid = slice.selectedUpid,
            isExporting = slice.isExporting,
            onDismiss = { viewModel.setShowCopyExportSheet(false) },
            onCopy = { spec ->
                viewModel.copyReport(
                    context = uiContext,
                    format = spec.wireName,
                    targetUpid = if (spec == ExportFormatSpec.ALL_APPS_BUGS_TXT) -1L else slice.selectedUpid,
                )
            },
            onSaveToDevice = onSaveToDevice,
            onShare = { ctx, spec -> viewModel.shareExport(ctx, spec) },
        )
    }
}

@Composable
private fun WorkspaceOmnibox(
    searchQuery: String,
    isSearchFocused: Boolean,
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
                        color = if (isSearchFocused) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.outlineVariant,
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
                            .padding(start = 10.dp, end = if (searchQuery.isNotEmpty()) 0.dp else 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Filled.Search,
                            contentDescription = null,
                            tint = if (isSearchFocused) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        Box(
                            modifier = Modifier.weight(1f),
                            contentAlignment = Alignment.CenterStart,
                        ) {
                            if (searchQuery.isEmpty()) {
                                Text(
                                    text = stringResource(R.string.search_placeholder),
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                            BasicTextField(
                                value = searchQuery,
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
                        if (searchQuery.isNotEmpty()) {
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
                    items = results,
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
