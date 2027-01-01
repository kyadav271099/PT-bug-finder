package com.perfetto.ptbugfinder.ui.screens

import android.os.Build
import android.view.View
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
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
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
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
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
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.boundsInRoot
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.perfetto.ptbugfinder.R
import com.perfetto.ptbugfinder.ui.LoadProgressUi
import com.perfetto.ptbugfinder.ui.MainUiState
import com.perfetto.ptbugfinder.ui.ProcessItem
import com.perfetto.ptbugfinder.ui.SliceDetailUi
import com.perfetto.ptbugfinder.ui.theme.PtSemanticColors
import kotlinx.coroutines.flow.StateFlow

private val FlatCardShape = RoundedCornerShape(8.dp)
private val PickerTitleTextStyle = TextStyle(
    fontSize = 13.sp,
    lineHeight = 18.sp,
    fontWeight = FontWeight.SemiBold,
)
private val PickerMonoTitleTextStyle = TextStyle(
    fontSize = 13.sp,
    lineHeight = 18.sp,
    fontWeight = FontWeight.SemiBold,
    fontFamily = FontFamily.Monospace,
)
private val PickerStatsTextStyle = TextStyle(
    fontSize = 10.sp,
    lineHeight = 14.sp,
    fontWeight = FontWeight.Medium,
    fontFamily = FontFamily.Monospace,
)
private val SidebarLabelTextStyle = TextStyle(
    fontSize = 12.sp,
    lineHeight = 16.sp,
    fontWeight = FontWeight.Medium,
)
private val SidebarMonoLabelTextStyle = TextStyle(
    fontSize = 12.sp,
    lineHeight = 16.sp,
    fontWeight = FontWeight.Medium,
    fontFamily = FontFamily.Monospace,
)

/**
 * Transparent Compose overlay for the Timeline workspace.
 *
 * Does NOT instantiate `VulkanTimelineSurfaceView` — the single permanent Vulkan surface lives
 * unconditionally in `MainActivity`. The top region stays completely uncovered so the native
 * Vulkan time ruler and its 120 FPS time-window HUD pill remain unobstructed.
 */
@Composable
fun TimelineScreen(
    state: MainUiState,
    loadProgressFlow: StateFlow<LoadProgressUi>,
    isExpanded: Boolean,
    onOpenTrace: () -> Unit,
    onDismissError: () -> Unit,
    onToggleSidebar: () -> Unit,
    onToggleGutter: () -> Unit,
    onToggleHideEmptyTracks: () -> Unit,
    onZoomIn: () -> Unit,
    onZoomOut: () -> Unit,
    onResetZoom: () -> Unit,
    onPrevBug: () -> Unit,
    onNextBug: () -> Unit,
    onToggleJankOnly: () -> Unit,
    onTogglePinMain: () -> Unit,
    onCycleClock: () -> Unit,
    onJumpWorstJank: () -> Unit,
    onDismissDetails: () -> Unit,
    onSelectProcess: (Long?) -> Unit,
    onOpenAppPicker: () -> Unit,
    onToggleAppsOnly: (Boolean) -> Unit,
    onAskAiSlice: (SliceDetailUi) -> Unit,
    onCopySlice: (SliceDetailUi) -> Unit,
    onCanvasRectChanged: (left: Int, top: Int, right: Int, bottom: Int) -> Unit = { _, _, _, _ -> },
    modifier: Modifier = Modifier,
) {
    val hasTrace = state.summary != null
    val bugCount = state.report.findings.size
    val androidAppCount = state.androidAppCount

    BackHandler(enabled = state.detailsDrawerVisible, onBack = onDismissDetails)

    Box(modifier = modifier.fillMaxSize()) {
        if (!hasTrace && !state.isLoadingTrace) {
            LaunchedEffect(Unit) {
                onCanvasRectChanged(0, 0, 0, 0)
            }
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

            if (sidebarOpen) {
                TrackSidebarPane(
                    visibleProcesses = state.sidebarProcesses.items,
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

            Column(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(start = if (sidebarOpen) 248.dp else 0.dp),
            ) {
                // Uncovered transparent slot: RootCanvasHostLayout dispatches pan/zoom/tap directly to
                // VulkanTimelineSurfaceView inside these bounds, bypassing ComposeView completely.
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxWidth()
                        .onGloballyPositioned { coords ->
                            val b = coords.boundsInRoot()
                            onCanvasRectChanged(b.left.toInt(), b.top.toInt(), b.right.toInt(), b.bottom.toInt())
                        },
                )

                // Bottom overlay stack keeps the top Vulkan time ruler & native live HUD pill 100% uncovered
                // and prevents TargetAppPickerBar from resizing the permanent Vulkan SurfaceView on load.
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    verticalArrangement = Arrangement.Bottom,
                ) {
                if (hasTrace || state.processes.isNotEmpty()) {
                    Surface(
                        color = MaterialTheme.colorScheme.surfaceContainerLow,
                        tonalElevation = 0.dp,
                        shadowElevation = 0.dp,
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Column(modifier = Modifier.fillMaxWidth()) {
                            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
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
                    }
                }
                TimelineFloatingActionStrip(
                    hasTrace = hasTrace,
                    trackGutterVisible = state.trackGutterVisible,
                    hideEmptyTracks = state.hideEmptyTracks,
                    showSidebarToggle = isExpanded,
                    sidebarVisible = state.trackSidebarVisible,
                    jankOnly = state.jankOnlyFilter,
                    pinMain = state.pinMainThreads,
                    clockLabel = state.timeDisplayMode.label,
                    bugCount = bugCount,
                    currentBugIndex = state.currentBugIndex,
                    onToggleSidebar = onToggleSidebar,
                    onZoomOut = onZoomOut,
                    onZoomIn = onZoomIn,
                    onResetZoom = onResetZoom,
                    onToggleGutter = onToggleGutter,
                    onToggleHideEmptyTracks = onToggleHideEmptyTracks,
                    onPrevBug = onPrevBug,
                    onNextBug = onNextBug,
                    onToggleJankOnly = onToggleJankOnly,
                    onTogglePinMain = onTogglePinMain,
                    onCycleClock = onCycleClock,
                    onJumpWorstJank = onJumpWorstJank,
                    modifier = Modifier.fillMaxWidth(),
                )

                if (state.detailsDrawerVisible) {
                    FloatingSliceDetailsDrawer(
                        slice = state.selectedSlice,
                        areaSummary = state.areaSummaryText,
                        onAskAi = onAskAiSlice,
                        onCopy = onCopySlice,
                        onDismiss = onDismissDetails,
                        modifier = if (isExpanded) {
                            Modifier
                                .align(Alignment.End)
                                .widthIn(max = 420.dp)
                                .padding(end = 12.dp, bottom = 8.dp)
                        } else {
                            Modifier.fillMaxWidth()
                        },
                    )
                }
            }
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
                        shape = FlatCardShape,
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
                                    shape = FlatCardShape,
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

@Composable
private fun LoadingProgressBanner(
    loadProgressFlow: StateFlow<LoadProgressUi>,
    modifier: Modifier = Modifier,
) {
    val progress by loadProgressFlow.collectAsStateWithLifecycle()
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainer,
        shape = FlatCardShape,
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
            val frac = progress.fraction.coerceIn(0f, 1f)
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(6.dp)
                    .background(MaterialTheme.colorScheme.surfaceContainerHighest, FlatCardShape),
            ) {
                if (frac > 0f) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth(frac)
                            .fillMaxHeight()
                            .background(MaterialTheme.colorScheme.primary, FlatCardShape),
                    )
                }
            }
        }
    }
}

@Composable
private fun TimelineFloatingActionStrip(
    hasTrace: Boolean,
    trackGutterVisible: Boolean,
    hideEmptyTracks: Boolean,
    showSidebarToggle: Boolean,
    sidebarVisible: Boolean,
    jankOnly: Boolean,
    pinMain: Boolean,
    clockLabel: String,
    bugCount: Int,
    currentBugIndex: Int,
    onToggleSidebar: () -> Unit,
    onZoomOut: () -> Unit,
    onZoomIn: () -> Unit,
    onResetZoom: () -> Unit,
    onToggleGutter: () -> Unit,
    onToggleHideEmptyTracks: () -> Unit,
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
            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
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
                    enabled = hasTrace,
                    onClick = onZoomOut,
                    testTag = "timeline_zoom_out_button",
                )
                StripCompactButton(
                    label = "+",
                    enabled = hasTrace,
                    onClick = onZoomIn,
                    testTag = "timeline_zoom_in_button",
                )
                OutlinedButton(
                    onClick = onResetZoom,
                    enabled = hasTrace,
                    shape = FlatCardShape,
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("reset_zoom_button"),
                ) {
                    Text("Fit All", maxLines = 1)
                }
                FilterChip(
                    selected = hideEmptyTracks,
                    onClick = onToggleHideEmptyTracks,
                    shape = FlatCardShape,
                    label = { Text(if (hideEmptyTracks) "Active Tracks" else "All Tracks", maxLines = 1) },
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("active_tracks_chip"),
                )
                FilterChip(
                    selected = trackGutterVisible,
                    onClick = onToggleGutter,
                    shape = FlatCardShape,
                    label = { Text("Labels", maxLines = 1) },
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("toggle_gutter_labels_chip"),
                )
                OutlinedButton(
                    onClick = onPrevBug,
                    enabled = hasTrace && bugCount > 0,
                    shape = FlatCardShape,
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("prev_bug_button"),
                ) {
                    Text("Prev Bug", maxLines = 1)
                }
                OutlinedButton(
                    onClick = onNextBug,
                    enabled = hasTrace && bugCount > 0,
                    shape = FlatCardShape,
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
                if (showSidebarToggle) {
                    FilterChip(
                        selected = sidebarVisible,
                        onClick = onToggleSidebar,
                        shape = FlatCardShape,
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
                    shape = FlatCardShape,
                    label = { Text("Jank Only", maxLines = 1) },
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("jank_only_chip"),
                )
                FilterChip(
                    selected = pinMain,
                    onClick = onTogglePinMain,
                    shape = FlatCardShape,
                    label = { Text("Pin Main", maxLines = 1) },
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("pin_main_chip"),
                )
                FilterChip(
                    selected = false,
                    onClick = onCycleClock,
                    shape = FlatCardShape,
                    label = { Text(clockLabel, maxLines = 1) },
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("clock_mode_chip"),
                )
                FilledTonalButton(
                    onClick = onJumpWorstJank,
                    enabled = hasTrace,
                    shape = FlatCardShape,
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("jump_worst_jank_button"),
                ) {
                    Icon(Icons.Filled.Warning, contentDescription = null)
                    Spacer(Modifier.width(4.dp))
                    Text("Worst Jank", maxLines = 1)
                }
            }
        }
    }
}

@Composable
private fun StripCompactButton(
    label: String,
    enabled: Boolean,
    onClick: () -> Unit,
    testTag: String,
) {
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        shape = FlatCardShape,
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
 * Zero elevation and consistent `RoundedCornerShape(8.dp)` avoid Adreno HWUI shader misses.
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
        shape = FlatCardShape,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
        tonalElevation = 0.dp,
        shadowElevation = 0.dp,
        modifier = modifier
            .then(if (expanded) Modifier.heightIn(max = 320.dp) else Modifier)
            .clickable(
                interactionSource = consumeClick,
                indication = null,
                onClick = {},
            )
            .testTag("details_drawer_panel"),
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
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
                            text = slice.formattedMetrics.ifEmpty {
                                "dur=${slice.durMs} ms · self=${slice.selfDurMs} ms · depth=${slice.depth}"
                            },
                            style = MaterialTheme.typography.labelMedium,
                            fontFamily = FontFamily.Monospace,
                            color = MaterialTheme.colorScheme.primary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        if (slice.args.isNotEmpty()) {
                            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                            val argColor = MaterialTheme.colorScheme.onSurfaceVariant
                            val argTextStyle = remember(argColor) {
                                PickerStatsTextStyle.copy(color = argColor)
                            }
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
                                    BasicText(
                                        text = "$k: $v",
                                        style = argTextStyle,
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
 * Flat, zero-shadow picker bar highlighting the full Android package name and pre-formatted
 * Rust stats string. Opens the searchable [AndroidAppPickerSheet].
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
        shape = FlatCardShape,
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
                Text(
                    text = selectedProcess?.primaryLabel ?: "All Processes",
                    style = MaterialTheme.typography.titleSmall,
                    fontFamily = if (selectedProcess?.isAndroidApp == true) FontFamily.Monospace else FontFamily.Default,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = if (selectedProcess != null) {
                        selectedProcess.formattedStats.ifEmpty {
                            "PID ${selectedProcess.pid} · ${selectedProcess.sliceCount} slices · ${selectedProcess.frameCount} frames"
                        }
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
    visibleProcesses: List<ProcessItem>,
    totalProcessCount: Int,
    androidAppCount: Int,
    selectedUpid: Long?,
    query: String,
    appsOnly: Boolean,
    onQueryChange: (String) -> Unit,
    onToggleAppsOnly: (Boolean) -> Unit,
    onSelectProcess: (Long?) -> Unit,
    onDismiss: () -> Unit,
) {
    val rootView = LocalView.current
    val focusManager = LocalFocusManager.current
    val keyboardController = LocalSoftwareKeyboardController.current
    val consumeClick = remember { MutableInteractionSource() }
    val scrimClick = remember { MutableInteractionSource() }
    var hasPickerInputFocus by remember { mutableStateOf(false) }

    // Strictly guard ImeTracker hide behind active picker input focus to prevent onRequestHide spam.
    val hideKeyboardAndClearFocus: () -> Unit = remember(focusManager, keyboardController, rootView) {
        {
            if (hasPickerInputFocus) {
                focusManager.clearFocus(force = true)
                hasPickerInputFocus = false
                if (isImeVisible(rootView)) {
                    keyboardController?.hide()
                }
            }
        }
    }
    val dismissAndHide: () -> Unit = remember(hideKeyboardAndClearFocus, onDismiss) {
        {
            hideKeyboardAndClearFocus()
            onDismiss()
        }
    }
    val selectAndHide: (Long?) -> Unit = remember(hideKeyboardAndClearFocus, onSelectProcess) {
        { upid ->
            hideKeyboardAndClearFocus()
            onSelectProcess(upid)
        }
    }

    DisposableEffect(hideKeyboardAndClearFocus) {
        onDispose {
            hideKeyboardAndClearFocus()
        }
    }

    BackHandler(onBack = dismissAndHide)

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(PtSemanticColors.ModalScrim)
            .clickable(
                interactionSource = scrimClick,
                indication = null,
                onClick = dismissAndHide,
            )
            .testTag("android_app_picker_sheet"),
        contentAlignment = Alignment.BottomCenter,
    ) {
        Surface(
            color = MaterialTheme.colorScheme.surfaceContainer,
            shape = FlatCardShape,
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
                    onClick = hideKeyboardAndClearFocus,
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
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text("Select Target Android App", style = MaterialTheme.typography.titleLarge)
                    IconButton(
                        onClick = dismissAndHide,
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
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                    keyboardActions = KeyboardActions(onSearch = { hideKeyboardAndClearFocus() }),
                    shape = FlatCardShape,
                    modifier = Modifier
                        .fillMaxWidth()
                        .onFocusChanged { hasPickerInputFocus = it.isFocused }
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
                        shape = FlatCardShape,
                        label = { Text("Android Apps Only ($androidAppCount)") },
                        modifier = Modifier
                            .heightIn(min = 48.dp)
                            .testTag("filter_android_apps_only"),
                    )
                    FilterChip(
                        selected = !appsOnly,
                        onClick = { onToggleAppsOnly(false) },
                        shape = FlatCardShape,
                        label = { Text("All Processes ($totalProcessCount)") },
                        modifier = Modifier
                            .heightIn(min = 48.dp)
                            .testTag("filter_all_processes"),
                    )
                }

                HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)

                val selectedRowBg = MaterialTheme.colorScheme.primaryContainer
                val defaultRowBg = MaterialTheme.colorScheme.surfaceContainerLow
                val selectedTextColor = MaterialTheme.colorScheme.onPrimaryContainer
                val defaultTextColor = MaterialTheme.colorScheme.onSurface
                val variantTextColor = MaterialTheme.colorScheme.onSurfaceVariant
                val primaryColor = MaterialTheme.colorScheme.primary
                val titleSelectedStyle = remember(selectedTextColor) { PickerTitleTextStyle.copy(color = selectedTextColor) }
                val titleDefaultStyle = remember(defaultTextColor) { PickerTitleTextStyle.copy(color = defaultTextColor) }
                val monoTitleSelectedStyle = remember(selectedTextColor) { PickerMonoTitleTextStyle.copy(color = selectedTextColor) }
                val monoTitleDefaultStyle = remember(defaultTextColor) { PickerMonoTitleTextStyle.copy(color = defaultTextColor) }
                val statsDefaultStyle = remember(variantTextColor) { PickerStatsTextStyle.copy(color = variantTextColor) }
                val statsDebugStyle = remember { PickerStatsTextStyle.copy(color = PtSemanticColors.High) }

                LazyColumn(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f, fill = false),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    item(key = "all_procs_row", contentType = "all_procs") {
                        val isSelected = selectedUpid == null
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(56.dp)
                                .background(if (isSelected) selectedRowBg else defaultRowBg, FlatCardShape)
                                .clickable(
                                    interactionSource = null,
                                    indication = null,
                                    onClick = { selectAndHide(null) },
                                )
                                .padding(horizontal = 12.dp)
                                .testTag("picker_all_processes_row"),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Column(modifier = Modifier.weight(1f)) {
                                Text(
                                    text = "All Processes (Unfiltered)",
                                    style = PickerTitleTextStyle,
                                    color = if (isSelected) selectedTextColor else defaultTextColor,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                Text(
                                    text = "$totalProcessCount processes across trace",
                                    style = PickerStatsTextStyle,
                                    color = variantTextColor,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                            if (isSelected) {
                                Icon(
                                    Icons.Filled.Check,
                                    contentDescription = "Selected",
                                    tint = primaryColor,
                                )
                            }
                        }
                    }

                    if (visibleProcesses.isEmpty()) {
                        item(key = "empty_filter_msg", contentType = "empty") {
                            Column(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .background(defaultRowBg, FlatCardShape)
                                    .padding(16.dp),
                                verticalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                Text(
                                    text = if (appsOnly && androidAppCount == 0) {
                                        "No Android user app packages detected in this trace."
                                    } else {
                                        "No processes match \"$query\"."
                                    },
                                    style = MaterialTheme.typography.bodySmall,
                                    color = variantTextColor,
                                )
                                if (appsOnly) {
                                    OutlinedButton(
                                        onClick = { onToggleAppsOnly(false) },
                                        shape = FlatCardShape,
                                    ) {
                                        Text("Show All Processes")
                                    }
                                }
                            }
                        }
                    } else {
                        items(
                            items = visibleProcesses,
                            key = { it.upid },
                            contentType = { "process_row" },
                        ) { proc ->
                            ProcessPickerRow(
                                proc = proc,
                                isSelected = selectedUpid == proc.upid,
                                selectedRowBg = selectedRowBg,
                                defaultRowBg = defaultRowBg,
                                titleSelectedStyle = titleSelectedStyle,
                                titleDefaultStyle = titleDefaultStyle,
                                monoTitleSelectedStyle = monoTitleSelectedStyle,
                                monoTitleDefaultStyle = monoTitleDefaultStyle,
                                statsDefaultStyle = statsDefaultStyle,
                                statsDebugStyle = statsDebugStyle,
                                primaryColor = primaryColor,
                                onClick = { selectAndHide(proc.upid) },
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

/**
 * Ultra-fast fixed-height (`56.dp`) flat process picker row backed by pre-formatted
 * `proc.formattedStats` and top-level cached `TextStyle`s — zero `Surface`, zero ripple
 * `IndicationNode` allocations, single-line ellipsis for `< 1.5 ms`/frame scrolling.
 */
@Composable
private fun ProcessPickerRow(
    proc: ProcessItem,
    isSelected: Boolean,
    selectedRowBg: Color,
    defaultRowBg: Color,
    titleSelectedStyle: TextStyle,
    titleDefaultStyle: TextStyle,
    monoTitleSelectedStyle: TextStyle,
    monoTitleDefaultStyle: TextStyle,
    statsDefaultStyle: TextStyle,
    statsDebugStyle: TextStyle,
    primaryColor: Color,
    onClick: () -> Unit,
) {
    val titleStyle = if (proc.isAndroidApp) {
        if (isSelected) monoTitleSelectedStyle else monoTitleDefaultStyle
    } else {
        if (isSelected) titleSelectedStyle else titleDefaultStyle
    }
    val statsText = remember(proc.formattedStats, proc.pid, proc.sliceCount, proc.frameCount) {
        proc.formattedStats.ifEmpty {
            "PID ${proc.pid} · ${proc.sliceCount} slices · ${proc.frameCount} frames"
        }
    }
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(56.dp)
            .background(if (isSelected) selectedRowBg else defaultRowBg, FlatCardShape)
            .clickable(
                interactionSource = null,
                indication = null,
                onClick = onClick,
            )
            .padding(horizontal = 12.dp)
            .testTag("picker_proc_${proc.pid}"),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            BasicText(
                text = proc.primaryLabel,
                style = titleStyle,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            BasicText(
                text = statsText,
                style = if (proc.isDebuggable) statsDebugStyle else statsDefaultStyle,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        if (isSelected) {
            Icon(
                Icons.Filled.Check,
                contentDescription = "Selected",
                tint = primaryColor,
            )
        }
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
            shape = FlatCardShape,
            elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
            border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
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
                    shape = FlatCardShape,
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
    visibleProcesses: List<ProcessItem>,
    selectedUpid: Long?,
    appsOnly: Boolean,
    onSelectProcess: (Long?) -> Unit,
    onOpenAppPicker: () -> Unit,
    onToggleAppsOnly: (Boolean) -> Unit,
    modifier: Modifier = Modifier,
) {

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
                    shape = FlatCardShape,
                    label = { Text("Apps", maxLines = 1) },
                    modifier = Modifier.weight(1f).heightIn(min = 48.dp),
                )
                FilterChip(
                    selected = !appsOnly,
                    onClick = { onToggleAppsOnly(false) },
                    shape = FlatCardShape,
                    label = { Text("All", maxLines = 1) },
                    modifier = Modifier.weight(1f).heightIn(min = 48.dp),
                )
            }
            val selBg = MaterialTheme.colorScheme.primaryContainer
            val defBg = MaterialTheme.colorScheme.surfaceContainer
            val selFg = MaterialTheme.colorScheme.onPrimaryContainer
            val defFg = MaterialTheme.colorScheme.onSurface
            val varFg = MaterialTheme.colorScheme.onSurfaceVariant
            val sTitleSel = remember(selFg) { SidebarLabelTextStyle.copy(color = selFg) }
            val sTitleDef = remember(defFg) { SidebarLabelTextStyle.copy(color = defFg) }
            val sMonoSel = remember(selFg) { SidebarMonoLabelTextStyle.copy(color = selFg) }
            val sMonoDef = remember(defFg) { SidebarMonoLabelTextStyle.copy(color = defFg) }
            val sStats = remember(varFg) { PickerStatsTextStyle.copy(color = varFg) }

            LazyColumn(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                item(key = "proc_all", contentType = "proc_all") {
                    val isSelected = selectedUpid == null
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 48.dp)
                            .background(if (isSelected) selBg else defBg, FlatCardShape)
                            .clickable(
                                interactionSource = null,
                                indication = null,
                                onClick = { onSelectProcess(null) },
                            )
                            .padding(horizontal = 10.dp, vertical = 8.dp)
                            .testTag("proc_all_chip"),
                        contentAlignment = Alignment.CenterStart,
                    ) {
                        BasicText(
                            text = "All processes",
                            style = if (isSelected) sTitleSel else sTitleDef,
                            maxLines = 1,
                        )
                    }
                }
                items(
                    items = visibleProcesses,
                    key = { it.upid },
                    contentType = { "proc_row" },
                ) { proc ->
                    val isSelected = selectedUpid == proc.upid
                    val labelStyle = if (proc.isAndroidApp) {
                        if (isSelected) sMonoSel else sMonoDef
                    } else {
                        if (isSelected) sTitleSel else sTitleDef
                    }
                    val compactText = remember(proc.compactStats, proc.pid, proc.sliceCount, proc.frameCount) {
                        proc.compactStats.ifEmpty {
                            "PID ${proc.pid} · ${proc.sliceCount}s · ${proc.frameCount}f"
                        }
                    }
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 48.dp)
                            .background(if (isSelected) selBg else defBg, FlatCardShape)
                            .clickable(
                                interactionSource = null,
                                indication = null,
                                onClick = { onSelectProcess(proc.upid) },
                            )
                            .padding(horizontal = 10.dp, vertical = 6.dp),
                        verticalArrangement = Arrangement.Center,
                    ) {
                        BasicText(
                            text = proc.primaryLabel,
                            style = labelStyle,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        BasicText(
                            text = compactText,
                            style = sStats,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
        }
    }
}

private fun isImeVisible(view: View): Boolean {
    return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        view.rootWindowInsets?.isVisible(android.view.WindowInsets.Type.ime()) == true
    } else {
        ViewCompat.getRootWindowInsets(view)?.isVisible(WindowInsetsCompat.Type.ime()) == true
    }
}
