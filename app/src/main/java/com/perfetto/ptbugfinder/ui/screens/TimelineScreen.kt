package com.perfetto.ptbugfinder.ui.screens

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material.icons.filled.Menu
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.perfetto.ptbugfinder.R
import com.perfetto.ptbugfinder.ui.LoadProgressUi
import com.perfetto.ptbugfinder.ui.MainUiState
import com.perfetto.ptbugfinder.ui.ProcessItem
import com.perfetto.ptbugfinder.ui.SliceDetailUi
import com.perfetto.ptbugfinder.ui.components.VulkanTimelineSurfaceView
import com.perfetto.ptbugfinder.ui.theme.PtSemanticColors
import java.util.Locale
import kotlinx.coroutines.flow.StateFlow

@Composable
fun TimelineScreen(
    state: MainUiState,
    viewportHudTextFlow: StateFlow<String>,
    loadProgressFlow: StateFlow<LoadProgressUi>,
    isExpanded: Boolean,
    onOpenTrace: () -> Unit,
    onDismissError: () -> Unit,
    onToggleSidebar: () -> Unit,
    onToggleGutter: () -> Unit,
    onZoomIn: () -> Unit,
    onZoomOut: () -> Unit,
    onResetZoom: () -> Unit,
    onPrevBug: () -> Unit,
    onNextBug: () -> Unit,
    onToggleJankOnly: () -> Unit,
    onTogglePinMain: () -> Unit,
    onCycleClock: () -> Unit,
    onJumpWorstJank: () -> Unit,
    onHitTest: (Float, Float) -> Unit,
    onSurfaceReady: () -> Unit,
    onViewportChanged: () -> Unit,
    onViewportSizeChanged: (Float, Float) -> Unit,
    onDismissDetails: () -> Unit,
    onSelectProcess: (Long?) -> Unit,
    onOpenAppPicker: () -> Unit,
    onToggleAppsOnly: (Boolean) -> Unit,
    onAskAiSlice: (SliceDetailUi) -> Unit,
    onCopySlice: (SliceDetailUi) -> Unit,
    modifier: Modifier = Modifier,
) {
    val hasTrace = state.summary != null
    val androidAppCount = remember(state.processes) { state.processes.count { it.isAndroidApp } }
    val bugCount = state.report.findings.size
    val inputLocked = state.isSearchFocused ||
        state.showProcessPickerSheet ||
        state.showCopyExportSheet ||
        state.showCommandPalette

    BackHandler(enabled = state.detailsDrawerVisible, onBack = onDismissDetails)

    Column(modifier = modifier.fillMaxSize()) {
        // Fixed-height Target App Picker bar sits above the Vulkan Box so opening/closing
        // slice details or overlays NEVER changes SurfaceView height.
        if (hasTrace || state.processes.isNotEmpty()) {
            TargetAppPickerBar(
                selectedProcess = state.selectedProcess,
                totalProcessCount = state.processes.size,
                androidAppCount = androidAppCount,
                onClick = onOpenAppPicker,
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 8.dp, vertical = 4.dp),
            )
        }

        // Root Box permanently mounts VulkanTimelineSurfaceView so toggling EmptyTraceHero,
        // LoadingProgressBanner, Error banner, TrackSidebarPane, Details Drawer, Search, or Export
        // overlays NEVER resizes or recreates the Vulkan SurfaceView.
        Box(modifier = Modifier.weight(1f).fillMaxWidth()) {
            VulkanTimelineSurfaceView(
                modifier = Modifier.fillMaxSize(),
                inputLocked = inputLocked || (!hasTrace && !state.isLoadingTrace),
                onSurfaceReady = onSurfaceReady,
                onTapHitTest = onHitTest,
                onViewportChanged = onViewportChanged,
                onViewportSizeChanged = onViewportSizeChanged,
            )

            if (!hasTrace && !state.isLoadingTrace) {
                Surface(
                    color = MaterialTheme.colorScheme.background,
                    tonalElevation = 0.dp,
                    shadowElevation = 0.dp,
                    modifier = Modifier.fillMaxSize(),
                ) {
                    EmptyTraceHero(onOpenTrace = onOpenTrace, rustAvailable = state.rustAvailable)
                }
            } else {
                val sidebarOpen = state.trackSidebarVisible && isExpanded
                // Floating Compact Timeline Action Strip pinned at TopCenter inside the Box.
                TimelineFloatingActionStrip(
                    hasTrace = hasTrace,
                    trackGutterVisible = state.trackGutterVisible,
                    showSidebarToggle = isExpanded,
                    sidebarVisible = state.trackSidebarVisible,
                    jankOnly = state.jankOnlyFilter,
                    pinMain = state.pinMainThreads,
                    clockLabel = state.timeDisplayMode.label,
                    bugCount = bugCount,
                    currentBugIndex = state.currentBugIndex,
                    viewportHudTextFlow = viewportHudTextFlow,
                    onToggleSidebar = onToggleSidebar,
                    onZoomOut = onZoomOut,
                    onZoomIn = onZoomIn,
                    onResetZoom = onResetZoom,
                    onToggleGutter = onToggleGutter,
                    onPrevBug = onPrevBug,
                    onNextBug = onNextBug,
                    onToggleJankOnly = onToggleJankOnly,
                    onTogglePinMain = onTogglePinMain,
                    onCycleClock = onCycleClock,
                    onJumpWorstJank = onJumpWorstJank,
                    modifier = Modifier
                        .align(Alignment.TopCenter)
                        .fillMaxWidth()
                        .padding(start = if (sidebarOpen) 248.dp else 0.dp),
                )

                if (sidebarOpen) {
                    TrackSidebarPane(
                        processes = state.processes,
                        selectedUpid = state.selectedUpid,
                        appsOnly = state.processPickerAppsOnly,
                        onSelectProcess = onSelectProcess,
                        onOpenAppPicker = onOpenAppPicker,
                        onToggleAppsOnly = onToggleAppsOnly,
                        modifier = Modifier
                            .align(Alignment.CenterStart)
                            .width(248.dp)
                            .fillMaxHeight(),
                    )
                }

                // Floating Info / Details Drawer overlay at BottomCenter (ZERO SurfaceView resize!).
                if (state.detailsDrawerVisible) {
                    FloatingSliceDetailsDrawer(
                        slice = state.selectedSlice,
                        areaSummary = state.areaSummaryText,
                        onAskAi = onAskAiSlice,
                        onCopy = onCopySlice,
                        onDismiss = onDismissDetails,
                        modifier = Modifier
                            .align(if (isExpanded) Alignment.BottomEnd else Alignment.BottomCenter)
                            .then(
                                if (isExpanded) {
                                    Modifier.widthIn(max = 420.dp).padding(end = 12.dp, bottom = 12.dp)
                                } else {
                                    Modifier.fillMaxWidth()
                                }
                            ),
                    )
                }
            }

            if (state.isLoadingTrace || state.loadError != null) {
                Column(
                    modifier = Modifier
                        .align(Alignment.TopCenter)
                        .fillMaxWidth()
                        .padding(horizontal = 12.dp, vertical = 8.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    if (state.isLoadingTrace) {
                        LoadingProgressBanner(
                            loadProgressFlow = loadProgressFlow,
                            modifier = Modifier.fillMaxWidth(),
                        )
                    }
                    state.loadError?.let { err ->
                        Surface(
                            color = MaterialTheme.colorScheme.errorContainer,
                            shape = MaterialTheme.shapes.small,
                            border = BorderStroke(1.dp, MaterialTheme.colorScheme.error),
                            tonalElevation = 0.dp,
                            shadowElevation = 0.dp,
                            modifier = Modifier
                                .fillMaxWidth()
                                .testTag("trace_error_banner"),
                        ) {
                            Column(
                                modifier = Modifier.padding(12.dp),
                                verticalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                Text(
                                    text = err,
                                    color = MaterialTheme.colorScheme.onErrorContainer,
                                    style = MaterialTheme.typography.bodySmall,
                                )
                                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                    FilledTonalButton(
                                        onClick = onOpenTrace,
                                        modifier = Modifier.testTag("error_open_trace_button"),
                                    ) {
                                        Text("Open Another Trace")
                                    }
                                    TextButton(
                                        onClick = onDismissError,
                                        modifier = Modifier.testTag("error_dismiss_button"),
                                    ) {
                                        Text("Dismiss")
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun LoadingProgressBanner(
    loadProgressFlow: StateFlow<LoadProgressUi>,
    modifier: Modifier = Modifier,
) {
    val progress by loadProgressFlow.collectAsStateWithLifecycle()
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainer,
        shape = MaterialTheme.shapes.small,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
        tonalElevation = 0.dp,
        shadowElevation = 0.dp,
        modifier = modifier.testTag("trace_loading_banner"),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp, vertical = 10.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = progress.stageLabel.ifEmpty { "Loading trace…" },
                    style = MaterialTheme.typography.bodySmall,
                    modifier = Modifier.weight(1f),
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = "${(progress.fraction * 100f).toInt()}%",
                    style = MaterialTheme.typography.labelMedium,
                    fontFamily = FontFamily.Monospace,
                    color = MaterialTheme.colorScheme.primary,
                )
            }
            LinearProgressIndicator(
                progress = { progress.fraction.coerceIn(0f, 1f) },
                modifier = Modifier.fillMaxWidth(),
            )
        }
    }
}

@Composable
private fun ViewportWindowBadge(
    viewportHudTextFlow: StateFlow<String>,
) {
    val text by viewportHudTextFlow.collectAsStateWithLifecycle()
    Surface(
        shape = MaterialTheme.shapes.small,
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
        tonalElevation = 0.dp,
        shadowElevation = 0.dp,
        modifier = Modifier.testTag("viewport_window_badge"),
    ) {
        Text(
            text = text,
            style = MaterialTheme.typography.labelSmall,
            fontFamily = FontFamily.Monospace,
            color = MaterialTheme.colorScheme.primary,
            maxLines = 1,
            modifier = Modifier.padding(horizontal = 8.dp, vertical = 6.dp),
        )
    }
}

@Composable
private fun TimelineFloatingActionStrip(
    hasTrace: Boolean,
    trackGutterVisible: Boolean,
    showSidebarToggle: Boolean,
    sidebarVisible: Boolean,
    jankOnly: Boolean,
    pinMain: Boolean,
    clockLabel: String,
    bugCount: Int,
    currentBugIndex: Int,
    viewportHudTextFlow: StateFlow<String>,
    onToggleSidebar: () -> Unit,
    onZoomOut: () -> Unit,
    onZoomIn: () -> Unit,
    onResetZoom: () -> Unit,
    onToggleGutter: () -> Unit,
    onPrevBug: () -> Unit,
    onNextBug: () -> Unit,
    onToggleJankOnly: () -> Unit,
    onTogglePinMain: () -> Unit,
    onCycleClock: () -> Unit,
    onJumpWorstJank: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerLow,
        tonalElevation = 0.dp,
        shadowElevation = 0.dp,
        modifier = modifier.testTag("timeline_action_strip"),
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState())
                    .padding(horizontal = 6.dp, vertical = 2.dp),
                horizontalArrangement = Arrangement.spacedBy(4.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                StripCompactButton(
                    label = "−",
                    contentDesc = "Zoom out",
                    enabled = hasTrace,
                    onClick = onZoomOut,
                    testTag = "timeline_zoom_out_button",
                )
                StripCompactButton(
                    label = "+",
                    contentDesc = "Zoom in",
                    enabled = hasTrace,
                    onClick = onZoomIn,
                    testTag = "timeline_zoom_in_button",
                )
                OutlinedButton(
                    onClick = onResetZoom,
                    enabled = hasTrace,
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("reset_zoom_button"),
                ) {
                    Text("Fit All", maxLines = 1)
                }
                FilterChip(
                    selected = trackGutterVisible,
                    onClick = onToggleGutter,
                    label = { Text("Labels", maxLines = 1) },
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("toggle_gutter_labels_chip"),
                )
                OutlinedButton(
                    onClick = onPrevBug,
                    enabled = hasTrace && bugCount > 0,
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("prev_bug_button"),
                ) {
                    Text("Prev Bug", maxLines = 1)
                }
                OutlinedButton(
                    onClick = onNextBug,
                    enabled = hasTrace && bugCount > 0,
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("next_bug_button"),
                ) {
                    val suffix = if (bugCount > 0 && currentBugIndex >= 0) {
                        " (${currentBugIndex + 1}/$bugCount)"
                    } else if (bugCount > 0) {
                        " ($bugCount)"
                    } else {
                        ""
                    }
                    Text("Next Bug$suffix", maxLines = 1)
                }
                ViewportWindowBadge(viewportHudTextFlow = viewportHudTextFlow)
                if (showSidebarToggle) {
                    FilterChip(
                        selected = sidebarVisible,
                        onClick = onToggleSidebar,
                        leadingIcon = { Icon(Icons.Filled.Menu, contentDescription = null) },
                        label = { Text("Tracks", maxLines = 1) },
                        modifier = Modifier
                            .heightIn(min = 48.dp)
                            .testTag("toggle_sidebar_button"),
                    )
                }
                FilterChip(
                    selected = jankOnly,
                    onClick = onToggleJankOnly,
                    label = { Text("Jank Only", maxLines = 1) },
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("jank_only_chip"),
                )
                FilterChip(
                    selected = pinMain,
                    onClick = onTogglePinMain,
                    label = { Text("Pin Main", maxLines = 1) },
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("pin_main_chip"),
                )
                FilterChip(
                    selected = false,
                    onClick = onCycleClock,
                    label = { Text(clockLabel, maxLines = 1) },
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("clock_mode_chip"),
                )
                FilledTonalButton(
                    onClick = onJumpWorstJank,
                    enabled = hasTrace,
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("jump_worst_jank_button"),
                ) {
                    Icon(Icons.Filled.Warning, contentDescription = null)
                    Spacer(Modifier.width(4.dp))
                    Text("Worst Jank", maxLines = 1)
                }
            }
            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
        }
    }
}

@Composable
private fun StripCompactButton(
    label: String,
    contentDesc: String,
    enabled: Boolean,
    onClick: () -> Unit,
    testTag: String,
) {
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        shape = MaterialTheme.shapes.small,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
        tonalElevation = 0.dp,
        shadowElevation = 0.dp,
        modifier = Modifier
            .heightIn(min = 48.dp)
            .widthIn(min = 48.dp)
            .clickable(enabled = enabled, onClick = onClick)
            .testTag(testTag),
    ) {
        Box(contentAlignment = Alignment.Center) {
            Text(
                text = label,
                style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.Bold,
                color = if (enabled) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

/**
 * Opaque floating bottom Info/Details Drawer overlay.
 * Placed inside the Timeline `Box` so opening, collapsing, expanding, or closing it causes
 * ZERO `SurfaceView` resizes and ZERO Vulkan swapchain recreations.
 */
@Composable
private fun FloatingSliceDetailsDrawer(
    slice: SliceDetailUi?,
    areaSummary: String?,
    onAskAi: (SliceDetailUi) -> Unit,
    onCopy: (SliceDetailUi) -> Unit,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier,
) {
    var expanded by remember(slice?.id) { mutableStateOf(true) }
    val consumeClick = remember { MutableInteractionSource() }

    Surface(
        color = MaterialTheme.colorScheme.surfaceContainer,
        shape = RoundedCornerShape(topStart = 16.dp, topEnd = 16.dp),
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
        tonalElevation = 0.dp,
        shadowElevation = 0.dp,
        modifier = modifier
            .then(
                if (expanded) {
                    Modifier.heightIn(max = 320.dp)
                } else {
                    Modifier
                }
            )
            .clickable(
                interactionSource = consumeClick,
                indication = null,
                onClick = {},
            )
            .testTag("details_drawer_panel"),
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
            // Drawer Header: Collapse/Expand toggle, one-tap Copy Slice for AI, Ask AI, and 48 dp Close (X).
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                    .heightIn(min = 48.dp)
                    .padding(start = 4.dp, end = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                IconButton(
                    onClick = { expanded = !expanded },
                    modifier = Modifier.testTag("toggle_details_expand_button"),
                ) {
                    Icon(
                        imageVector = if (expanded) Icons.Filled.KeyboardArrowDown else Icons.Filled.KeyboardArrowUp,
                        contentDescription = if (expanded) "Collapse details" else "Expand details",
                        tint = MaterialTheme.colorScheme.onSurface,
                    )
                }
                Text(
                    text = slice?.name ?: "Slice Details",
                    style = MaterialTheme.typography.titleSmall,
                    color = MaterialTheme.colorScheme.onSurface,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier
                        .weight(1f)
                        .clickable { expanded = !expanded },
                )
                if (slice != null) {
                    TextButton(
                        onClick = { onCopy(slice) },
                        modifier = Modifier
                            .heightIn(min = 48.dp)
                            .testTag("copy_slice_button"),
                    ) {
                        Text("Copy Slice for AI", maxLines = 1)
                    }
                    TextButton(
                        onClick = { onAskAi(slice) },
                        modifier = Modifier
                            .heightIn(min = 48.dp)
                            .testTag("ask_ai_slice_button"),
                    ) {
                        Text("Ask AI", maxLines = 1)
                    }
                }
                IconButton(
                    onClick = onDismiss,
                    modifier = Modifier.testTag("close_details_drawer_button"),
                ) {
                    Icon(
                        imageVector = Icons.Filled.Close,
                        contentDescription = "Close details panel",
                        tint = MaterialTheme.colorScheme.onSurface,
                    )
                }
            }

            if (expanded) {
                HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 14.dp, vertical = 10.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    if (slice == null) {
                        Text(
                            text = areaSummary
                                ?: "Tap any slice on the Vulkan timeline to inspect args, duration, thread state, and ask AI for fixes.",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    } else {
                        Text(
                            text = "${slice.processName} · ${slice.threadName} (tid=${slice.tid})",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = "dur=${slice.durMs.format2()} ms · self=${slice.selfDurMs.format2()} ms · depth=${slice.depth} · @ ${(slice.tsNs / 1_000_000.0).format2()} ms",
                            style = MaterialTheme.typography.labelMedium,
                            fontFamily = FontFamily.Monospace,
                            color = MaterialTheme.colorScheme.primary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        if (slice.args.isNotEmpty()) {
                            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                            LazyColumn(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .heightIn(max = 160.dp),
                                verticalArrangement = Arrangement.spacedBy(3.dp),
                            ) {
                                itemsIndexed(
                                    items = slice.args,
                                    key = { idx, arg -> "${idx}_${arg.first}" },
                                    contentType = { _, _ -> "slice_arg" },
                                ) { _, (k, v) ->
                                    Text(
                                        text = "$k: $v",
                                        style = MaterialTheme.typography.labelSmall,
                                        fontFamily = FontFamily.Monospace,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/**
 * Flat, zero-shadow top picker bar highlighting the full Android package name, PID badge,
 * slice/frame counts, and debuggable warning badge. Opens the searchable [AndroidAppPickerSheet].
 */
@Composable
fun TargetAppPickerBar(
    selectedProcess: ProcessItem?,
    totalProcessCount: Int,
    androidAppCount: Int,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainer,
        shape = MaterialTheme.shapes.small,
        tonalElevation = 0.dp,
        shadowElevation = 0.dp,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
        modifier = modifier
            .heightIn(min = 48.dp)
            .clickable(onClick = onClick)
            .testTag("target_app_picker_bar"),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Text(
                        text = selectedProcess?.primaryLabel ?: "All Processes",
                        style = MaterialTheme.typography.titleSmall,
                        fontFamily = if (selectedProcess?.isAndroidApp == true) FontFamily.Monospace else FontFamily.Default,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f, fill = false),
                    )
                    if (selectedProcess != null) {
                        FlatBadge(
                            text = "PID ${selectedProcess.pid}",
                            textColor = MaterialTheme.colorScheme.primary,
                        )
                        if (selectedProcess.isDebuggable) {
                            FlatBadge(
                                text = "DEBUGGABLE",
                                textColor = PtSemanticColors.High,
                            )
                        }
                    }
                }
                Text(
                    text = if (selectedProcess != null) {
                        "${selectedProcess.sliceCount} slices · ${selectedProcess.frameCount} frames · ${selectedProcess.threadCount} threads"
                    } else {
                        "$androidAppCount Android apps · $totalProcessCount total processes"
                    },
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Text(
                text = "Switch",
                style = MaterialTheme.typography.labelLarge,
                color = MaterialTheme.colorScheme.primary,
            )
        }
    }
}

/**
 * Flat in-window searchable Android App Picker overlay (`Box` + dark scrim `0xB3000000`).
 * Avoids `ModalBottomSheet` separate Window / `BLASTBufferQueue` creation and Adreno HWUI stalls.
 */
@Composable
fun AndroidAppPickerSheet(
    processes: List<ProcessItem>,
    selectedUpid: Long?,
    query: String,
    appsOnly: Boolean,
    onQueryChange: (String) -> Unit,
    onToggleAppsOnly: (Boolean) -> Unit,
    onSelectProcess: (Long?) -> Unit,
    onDismiss: () -> Unit,
) {
    val consumeClick = remember { MutableInteractionSource() }
    val scrimClick = remember { MutableInteractionSource() }
    val androidAppCount = remember(processes) { processes.count { it.isAndroidApp } }
    val filtered = remember(processes, query, appsOnly) {
        val needle = query.trim().lowercase(Locale.US)
        processes.filter { proc ->
            if (appsOnly && !proc.isAndroidApp) return@filter false
            if (needle.isEmpty()) return@filter true
            proc.packageName.lowercase(Locale.US).contains(needle) ||
                proc.displayLabel.lowercase(Locale.US).contains(needle) ||
                proc.processName.lowercase(Locale.US).contains(needle) ||
                proc.pid.toString().contains(needle) ||
                proc.uid.toString().contains(needle)
        }
    }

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
            .testTag("android_app_picker_sheet"),
        contentAlignment = Alignment.BottomCenter,
    ) {
        Surface(
            color = MaterialTheme.colorScheme.surfaceContainer,
            shape = RoundedCornerShape(topStart = 20.dp, topEnd = 20.dp),
            tonalElevation = 0.dp,
            shadowElevation = 0.dp,
            border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
            modifier = Modifier
                .fillMaxWidth()
                .widthIn(max = 680.dp)
                .heightIn(max = 640.dp)
                .clickable(
                    interactionSource = consumeClick,
                    indication = null,
                    onClick = {},
                ),
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .navigationBarsPadding()
                    .padding(horizontal = 16.dp)
                    .padding(top = 12.dp, bottom = 12.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Box(
                    modifier = Modifier
                        .align(Alignment.CenterHorizontally)
                        .width(36.dp)
                        .height(4.dp)
                        .background(
                            color = MaterialTheme.colorScheme.outline,
                            shape = RoundedCornerShape(2.dp),
                        ),
                )

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text("Select Target Android App", style = MaterialTheme.typography.titleLarge)
                    IconButton(
                        onClick = onDismiss,
                        modifier = Modifier.testTag("close_app_picker_button"),
                    ) {
                        Icon(
                            imageVector = Icons.Filled.Close,
                            contentDescription = stringResource(R.string.action_close),
                        )
                    }
                }

                OutlinedTextField(
                    value = query,
                    onValueChange = onQueryChange,
                    placeholder = { Text("Search package, process, PID, UID…", maxLines = 1) },
                    leadingIcon = { Icon(Icons.Filled.Search, contentDescription = null) },
                    singleLine = true,
                    modifier = Modifier
                        .fillMaxWidth()
                        .testTag("app_picker_search_input"),
                )

                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    FilterChip(
                        selected = appsOnly,
                        onClick = { onToggleAppsOnly(true) },
                        label = { Text("Android Apps Only ($androidAppCount)") },
                        modifier = Modifier.testTag("filter_android_apps_only"),
                    )
                    FilterChip(
                        selected = !appsOnly,
                        onClick = { onToggleAppsOnly(false) },
                        label = { Text("All Processes (${processes.size})") },
                        modifier = Modifier.testTag("filter_all_processes"),
                    )
                }

                HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)

                LazyColumn(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f, fill = false),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    item(key = "all_procs_row", contentType = "all_procs") {
                        val isSelected = selectedUpid == null
                        Surface(
                            color = if (isSelected) MaterialTheme.colorScheme.primaryContainer else MaterialTheme.colorScheme.surfaceContainerLow,
                            shape = MaterialTheme.shapes.small,
                            tonalElevation = 0.dp,
                            shadowElevation = 0.dp,
                            modifier = Modifier
                                .fillMaxWidth()
                                .heightIn(min = 52.dp)
                                .clickable { onSelectProcess(null) }
                                .testTag("picker_all_processes_row"),
                        ) {
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(horizontal = 12.dp, vertical = 10.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.SpaceBetween,
                            ) {
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(
                                        text = "All Processes (Unfiltered)",
                                        style = MaterialTheme.typography.titleSmall,
                                        color = if (isSelected) MaterialTheme.colorScheme.onPrimaryContainer else MaterialTheme.colorScheme.onSurface,
                                    )
                                    Text(
                                        text = "${processes.size} processes across trace",
                                        style = MaterialTheme.typography.labelSmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                                if (isSelected) {
                                    Icon(
                                        Icons.Filled.Check,
                                        contentDescription = "Selected",
                                        tint = MaterialTheme.colorScheme.primary,
                                    )
                                }
                            }
                        }
                    }

                    if (filtered.isEmpty()) {
                        item(key = "empty_filter_msg", contentType = "empty") {
                            Surface(
                                color = MaterialTheme.colorScheme.surfaceContainerLow,
                                shape = MaterialTheme.shapes.small,
                                tonalElevation = 0.dp,
                                shadowElevation = 0.dp,
                                modifier = Modifier.fillMaxWidth(),
                            ) {
                                Column(
                                    modifier = Modifier.padding(16.dp),
                                    verticalArrangement = Arrangement.spacedBy(8.dp),
                                ) {
                                    Text(
                                        text = if (appsOnly && androidAppCount == 0) {
                                            "No Android user app packages detected in this trace."
                                        } else {
                                            "No processes match \"$query\"."
                                        },
                                        style = MaterialTheme.typography.bodySmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                    if (appsOnly) {
                                        OutlinedButton(onClick = { onToggleAppsOnly(false) }) {
                                            Text("Show All Processes")
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        items(
                            items = filtered,
                            key = { it.upid },
                            contentType = { "process_row" },
                        ) { proc ->
                            ProcessPickerRow(
                                proc = proc,
                                isSelected = selectedUpid == proc.upid,
                                onClick = { onSelectProcess(proc.upid) },
                            )
                        }
                    }

                    item(key = "bottom_pad", contentType = "spacer") {
                        Spacer(Modifier.height(12.dp))
                    }
                }
            }
        }
    }
}

@Composable
private fun ProcessPickerRow(
    proc: ProcessItem,
    isSelected: Boolean,
    onClick: () -> Unit,
) {
    Surface(
        color = if (isSelected) MaterialTheme.colorScheme.primaryContainer else MaterialTheme.colorScheme.surfaceContainerLow,
        shape = MaterialTheme.shapes.small,
        tonalElevation = 0.dp,
        shadowElevation = 0.dp,
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 56.dp)
            .clickable(onClick = onClick)
            .testTag("picker_proc_${proc.pid}"),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Text(
                    text = proc.primaryLabel,
                    style = MaterialTheme.typography.titleSmall,
                    fontFamily = if (proc.isAndroidApp) FontFamily.Monospace else FontFamily.Default,
                    fontWeight = FontWeight.SemiBold,
                    color = if (isSelected) MaterialTheme.colorScheme.onPrimaryContainer else MaterialTheme.colorScheme.onSurface,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                proc.secondaryProcessHint?.let { hint ->
                    Text(
                        text = hint,
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Row(
                    modifier = Modifier.horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    FlatBadge(text = "PID ${proc.pid}", textColor = MaterialTheme.colorScheme.primary)
                    if (proc.uid > 0) {
                        FlatBadge(text = "UID ${proc.uid}", textColor = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                    if (proc.isAndroidApp) {
                        FlatBadge(text = "APP", textColor = PtSemanticColors.Healthy)
                    }
                    if (proc.isDebuggable) {
                        FlatBadge(text = "DEBUGGABLE", textColor = PtSemanticColors.High)
                    }
                }
                Text(
                    text = buildString {
                        append("${proc.sliceCount} slices · ${proc.frameCount} frames · ${proc.threadCount} threads")
                        if (proc.bugCount > 0) append(" · ${proc.bugCount} bugs")
                    },
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            if (isSelected) {
                Icon(
                    Icons.Filled.Check,
                    contentDescription = "Selected",
                    tint = MaterialTheme.colorScheme.primary,
                )
            }
        }
    }
}

@Composable
private fun FlatBadge(
    text: String,
    textColor: Color,
) {
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerHighest,
        shape = MaterialTheme.shapes.small,
        tonalElevation = 0.dp,
        shadowElevation = 0.dp,
    ) {
        Text(
            text = text,
            style = MaterialTheme.typography.labelSmall,
            color = textColor,
            maxLines = 1,
            modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
        )
    }
}

@Composable
private fun EmptyTraceHero(
    onOpenTrace: () -> Unit,
    rustAvailable: Boolean,
) {
    Box(
        modifier = Modifier
            .fillMaxSize()
            .padding(24.dp),
        contentAlignment = Alignment.Center,
    ) {
        Card(
            colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLow),
            elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
            modifier = Modifier.fillMaxWidth(),
        ) {
            Column(
                modifier = Modifier.padding(24.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
                horizontalAlignment = Alignment.Start,
            ) {
                Text(
                    text = stringResource(R.string.empty_trace_title),
                    style = MaterialTheme.typography.headlineMedium,
                )
                Text(
                    text = stringResource(R.string.empty_trace_subtitle),
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                if (!rustAvailable) {
                    Text(
                        text = stringResource(R.string.native_missing_banner),
                        style = MaterialTheme.typography.bodySmall,
                        color = PtSemanticColors.Medium,
                    )
                }
                Spacer(Modifier.height(4.dp))
                Button(
                    onClick = onOpenTrace,
                    modifier = Modifier.testTag("empty_open_trace_button"),
                ) {
                    Icon(Icons.Filled.PlayArrow, contentDescription = null)
                    Spacer(Modifier.width(8.dp))
                    Text(stringResource(R.string.action_open_trace))
                }
            }
        }
    }
}

@Composable
private fun TrackSidebarPane(
    processes: List<ProcessItem>,
    selectedUpid: Long?,
    appsOnly: Boolean,
    onSelectProcess: (Long?) -> Unit,
    onOpenAppPicker: () -> Unit,
    onToggleAppsOnly: (Boolean) -> Unit,
    modifier: Modifier = Modifier,
) {
    val visibleProcesses = remember(processes, appsOnly) {
        if (appsOnly) {
            processes.filter { it.isAndroidApp }
        } else {
            processes
        }
    }

    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerLow,
        tonalElevation = 0.dp,
        shadowElevation = 0.dp,
        modifier = modifier,
    ) {
        Column(modifier = Modifier.fillMaxSize().padding(10.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text("Target Apps", style = MaterialTheme.typography.titleSmall)
                IconButton(
                    onClick = onOpenAppPicker,
                    modifier = Modifier.testTag("sidebar_search_apps_button"),
                ) {
                    Icon(Icons.Filled.Search, contentDescription = "Search apps")
                }
            }
            Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                FilterChip(
                    selected = appsOnly,
                    onClick = { onToggleAppsOnly(true) },
                    label = { Text("Apps", maxLines = 1) },
                    modifier = Modifier.weight(1f),
                )
                FilterChip(
                    selected = !appsOnly,
                    onClick = { onToggleAppsOnly(false) },
                    label = { Text("All", maxLines = 1) },
                    modifier = Modifier.weight(1f),
                )
            }
            LazyColumn(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                item(key = "proc_all", contentType = "proc_all") {
                    FilterChip(
                        selected = selectedUpid == null,
                        onClick = { onSelectProcess(null) },
                        label = { Text("All processes") },
                        modifier = Modifier.fillMaxWidth().testTag("proc_all_chip"),
                    )
                }
                items(
                    items = visibleProcesses,
                    key = { it.upid },
                    contentType = { "proc_chip" },
                ) { proc ->
                    FilterChip(
                        selected = selectedUpid == proc.upid,
                        onClick = { onSelectProcess(proc.upid) },
                        label = {
                            Column {
                                Text(
                                    text = proc.primaryLabel,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    fontFamily = if (proc.isAndroidApp) FontFamily.Monospace else FontFamily.Default,
                                    style = MaterialTheme.typography.bodySmall,
                                )
                                Text(
                                    text = buildString {
                                        append("PID ${proc.pid} · ${proc.sliceCount}s · ${proc.frameCount}f")
                                        if (proc.isDebuggable) append(" · DBG")
                                    },
                                    style = MaterialTheme.typography.labelSmall,
                                    maxLines = 1,
                                )
                            }
                        },
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
            }
        }
    }
}

private fun Double.format2(): String = String.format(Locale.US, "%.2f", this)
