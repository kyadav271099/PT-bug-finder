package com.perfetto.ptbugfinder.ui.screens

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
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
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Menu
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.perfetto.ptbugfinder.R
import com.perfetto.ptbugfinder.ui.MainUiState
import com.perfetto.ptbugfinder.ui.ProcessItem
import com.perfetto.ptbugfinder.ui.SliceDetailUi
import com.perfetto.ptbugfinder.ui.components.VulkanTimelineSurfaceView
import com.perfetto.ptbugfinder.ui.theme.PtSemanticColors
import java.util.Locale

@Composable
fun TimelineScreen(
    state: MainUiState,
    isExpanded: Boolean,
    onOpenTrace: () -> Unit,
    onDismissError: () -> Unit,
    onToggleSidebar: () -> Unit,
    onToggleJankOnly: () -> Unit,
    onTogglePinMain: () -> Unit,
    onCycleClock: () -> Unit,
    onJumpWorstJank: () -> Unit,
    onHitTest: (Float, Float) -> Unit,
    onSurfaceReady: () -> Unit,
    onViewportChanged: () -> Unit,
    onViewportSizeChanged: (Float, Float) -> Unit,
    onDismissDetails: () -> Unit,
    onResetZoom: () -> Unit,
    onSelectProcess: (Long?) -> Unit,
    onOpenAppPicker: () -> Unit,
    onToggleAppsOnly: (Boolean) -> Unit,
    onAskAiSlice: (SliceDetailUi) -> Unit,
    onCopySlice: (SliceDetailUi) -> Unit,
    modifier: Modifier = Modifier,
) {
    BackHandler(enabled = state.detailsDrawerVisible, onBack = onDismissDetails)

    Column(modifier = modifier.fillMaxSize()) {
        if (state.summary != null || state.processes.isNotEmpty()) {
            TargetAppPickerBar(
                selectedProcess = state.selectedProcess,
                totalProcessCount = state.processes.size,
                androidAppCount = state.processes.count { it.isAndroidApp },
                onClick = onOpenAppPicker,
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 8.dp, vertical = 4.dp),
            )
        }

        // Compact flat control ribbon matching ui.perfetto.dev ergonomics (zero HWUI shadow shaders).
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(MaterialTheme.colorScheme.surfaceContainerLow)
                .horizontalScroll(rememberScrollState())
                .padding(horizontal = 8.dp, vertical = 4.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            FilterChip(
                selected = state.trackSidebarVisible && isExpanded,
                onClick = onToggleSidebar,
                leadingIcon = { Icon(Icons.Filled.Menu, contentDescription = null) },
                label = { Text("Tracks", maxLines = 1) },
                modifier = Modifier.testTag("toggle_sidebar_button"),
            )
            OutlinedButton(
                onClick = onResetZoom,
                enabled = state.summary != null,
                modifier = Modifier.testTag("reset_zoom_button"),
            ) {
                Text("Fit All", maxLines = 1)
            }
            FilterChip(
                selected = state.jankOnlyFilter,
                onClick = onToggleJankOnly,
                label = { Text("Jank Only") },
                modifier = Modifier.testTag("jank_only_chip"),
            )
            FilterChip(
                selected = state.pinMainThreads,
                onClick = onTogglePinMain,
                label = { Text("Pin Main") },
                modifier = Modifier.testTag("pin_main_chip"),
            )
            FilterChip(
                selected = false,
                onClick = onCycleClock,
                label = { Text(state.timeDisplayMode.label) },
                modifier = Modifier.testTag("clock_mode_chip"),
            )
            FilledTonalButton(
                onClick = onJumpWorstJank,
                modifier = Modifier.testTag("jump_worst_jank_button"),
            ) {
                Icon(Icons.Filled.Warning, contentDescription = null)
                Spacer(Modifier.width(6.dp))
                Text("Worst Jank")
            }
            if (state.perfHud.vkVersion != "—") {
                Surface(
                    shape = MaterialTheme.shapes.small,
                    color = MaterialTheme.colorScheme.surfaceContainerHigh,
                    tonalElevation = 0.dp,
                    shadowElevation = 0.dp,
                ) {
                    Text(
                        text = "VK ${state.perfHud.vkVersion} · ${state.perfHud.drawCalls} dc · ${state.perfHud.cpuMs.format1()}ms",
                        style = MaterialTheme.typography.labelSmall,
                        color = if (state.perfHud.thermallyThrottled) PtSemanticColors.Medium else MaterialTheme.colorScheme.primary,
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                    )
                }
            }
        }

        if (state.isLoadingTrace) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(MaterialTheme.colorScheme.surfaceContainer)
                    .padding(horizontal = 16.dp, vertical = 10.dp)
                    .testTag("trace_loading_banner"),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = state.loadStageLabel.ifEmpty { "Loading trace…" },
                        style = MaterialTheme.typography.bodySmall,
                        modifier = Modifier.weight(1f),
                        maxLines = 2,
                    )
                    Text(
                        text = "${(state.loadProgressFraction * 100f).toInt()}%",
                        style = MaterialTheme.typography.labelMedium,
                        fontFamily = FontFamily.Monospace,
                        color = MaterialTheme.colorScheme.primary,
                    )
                }
                LinearProgressIndicator(
                    progress = { state.loadProgressFraction.coerceIn(0f, 1f) },
                    modifier = Modifier.fillMaxWidth(),
                )
            }
        }

        state.loadError?.let { err ->
            Card(
                colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.errorContainer),
                elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 12.dp, vertical = 8.dp)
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

        if (state.summary == null && !state.isLoadingTrace) {
            EmptyTraceHero(onOpenTrace = onOpenTrace, rustAvailable = state.rustAvailable)
        } else {
            Row(modifier = Modifier.weight(1f).fillMaxWidth()) {
                // Plain conditional avoids HWUI clip/alpha animation layers next to Vulkan SurfaceView.
                if (state.trackSidebarVisible && isExpanded) {
                    TrackSidebarPane(
                        state = state,
                        onSelectProcess = onSelectProcess,
                        onOpenAppPicker = onOpenAppPicker,
                        onToggleAppsOnly = onToggleAppsOnly,
                        modifier = Modifier
                            .width(260.dp)
                            .fillMaxHeight(),
                    )
                }

                Box(modifier = Modifier.weight(1f).fillMaxHeight()) {
                    VulkanTimelineSurfaceView(
                        modifier = Modifier.fillMaxSize(),
                        inputLocked = state.isSearchFocused || state.showProcessPickerSheet,
                        onSurfaceReady = onSurfaceReady,
                        onTapHitTest = onHitTest,
                        onViewportChanged = onViewportChanged,
                        onViewportSizeChanged = onViewportSizeChanged,
                    )
                }

                if (isExpanded && state.detailsDrawerVisible) {
                    SliceDetailsPane(
                        slice = state.selectedSlice,
                        areaSummary = state.areaSummaryText,
                        onAskAi = onAskAiSlice,
                        onCopy = onCopySlice,
                        onDismiss = onDismissDetails,
                        modifier = Modifier
                            .width(300.dp)
                            .fillMaxHeight(),
                    )
                }
            }

            if (!isExpanded && state.detailsDrawerVisible) {
                HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                SliceDetailsPane(
                    slice = state.selectedSlice,
                    areaSummary = state.areaSummaryText,
                    onAskAi = onAskAiSlice,
                    onCopy = onCopySlice,
                    onDismiss = onDismissDetails,
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 160.dp, max = 230.dp),
                )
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
        modifier = modifier
            .heightIn(min = 48.dp)
            .clickable(onClick = onClick)
            .testTag("target_app_picker_bar"),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 8.dp),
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
 * Full-screen-capable searchable modal bottom sheet listing Android apps by full package name
 * (`com.example.app`) with an "Android Apps Only" toggle (default ON) vs "All Processes".
 */
@OptIn(ExperimentalMaterial3Api::class)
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
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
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

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = MaterialTheme.colorScheme.surfaceContainer,
        tonalElevation = 0.dp,
        scrimColor = PtSemanticColors.ModalScrim,
        dragHandle = {
            Box(
                modifier = Modifier
                    .padding(vertical = 12.dp)
                    .width(36.dp)
                    .height(4.dp)
                    .background(
                        color = MaterialTheme.colorScheme.outline,
                        shape = RoundedCornerShape(2.dp),
                    ),
            )
        },
        modifier = Modifier.testTag("android_app_picker_sheet"),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .heightIn(max = 620.dp)
                .padding(horizontal = 16.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text("Select Target Android App", style = MaterialTheme.typography.titleLarge)
                TextButton(onClick = onDismiss) {
                    Text(stringResource(R.string.action_close))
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
                    label = { Text("All Processes (incl. System/Kernel, ${processes.size})") },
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
                item(key = "all_procs_row") {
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
                    item(key = "empty_filter_msg") {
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
                    items(items = filtered, key = { it.upid }) { proc ->
                        ProcessPickerRow(
                            proc = proc,
                            isSelected = selectedUpid == proc.upid,
                            onClick = { onSelectProcess(proc.upid) },
                        )
                    }
                }

                item(key = "bottom_pad") {
                    Spacer(Modifier.height(20.dp))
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
    textColor: androidx.compose.ui.graphics.Color,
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
    state: MainUiState,
    onSelectProcess: (Long?) -> Unit,
    onOpenAppPicker: () -> Unit,
    onToggleAppsOnly: (Boolean) -> Unit,
    modifier: Modifier = Modifier,
) {
    val visibleProcesses = remember(state.processes, state.processPickerAppsOnly) {
        if (state.processPickerAppsOnly) {
            state.processes.filter { it.isAndroidApp }
        } else {
            state.processes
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
                    selected = state.processPickerAppsOnly,
                    onClick = { onToggleAppsOnly(true) },
                    label = { Text("Apps", maxLines = 1) },
                    modifier = Modifier.weight(1f),
                )
                FilterChip(
                    selected = !state.processPickerAppsOnly,
                    onClick = { onToggleAppsOnly(false) },
                    label = { Text("All", maxLines = 1) },
                    modifier = Modifier.weight(1f),
                )
            }
            LazyColumn(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                item(key = "proc_all") {
                    FilterChip(
                        selected = state.selectedUpid == null,
                        onClick = { onSelectProcess(null) },
                        label = { Text("All processes") },
                        modifier = Modifier.fillMaxWidth().testTag("proc_all_chip"),
                    )
                }
                items(visibleProcesses, key = { it.upid }) { proc ->
                    FilterChip(
                        selected = state.selectedUpid == proc.upid,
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

@Composable
private fun SliceDetailsPane(
    slice: SliceDetailUi?,
    areaSummary: String?,
    onAskAi: (SliceDetailUi) -> Unit,
    onCopy: (SliceDetailUi) -> Unit,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainer,
        tonalElevation = 0.dp,
        shadowElevation = 0.dp,
        modifier = modifier.testTag("details_drawer_panel"),
    ) {
        Column(
            modifier = Modifier.fillMaxSize(),
        ) {
            // Clear drag-handle + Hide tap bar and high-contrast 48.dp Close button.
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                    .heightIn(min = 48.dp)
                    .clickable(onClick = onDismiss)
                    .padding(start = 12.dp, end = 4.dp)
                    .testTag("hide_details_drawer_bar"),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Box(
                    modifier = Modifier
                        .width(32.dp)
                        .height(4.dp)
                        .background(
                            color = MaterialTheme.colorScheme.outline,
                            shape = RoundedCornerShape(2.dp),
                        ),
                )
                Text(
                    text = if (slice != null) "Details · Hide" else "Inspector · Hide",
                    style = MaterialTheme.typography.labelLarge,
                    color = MaterialTheme.colorScheme.onSurface,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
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
            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)

            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f)
                    .padding(12.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (slice == null) {
                    Text(
                        text = areaSummary ?: "Tap any slice on the Vulkan timeline to inspect args, duration, thread state, and ask AI for fixes.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                } else {
                    Text(slice.name, style = MaterialTheme.typography.titleSmall, maxLines = 2, overflow = TextOverflow.Ellipsis)
                    Text(
                        text = "${slice.processName} · ${slice.threadName} (tid=${slice.tid})",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = "dur=${slice.durMs.format2()} ms · self=${slice.selfDurMs.format2()} ms · depth=${slice.depth}",
                        style = MaterialTheme.typography.labelMedium,
                        fontFamily = FontFamily.Monospace,
                        color = MaterialTheme.colorScheme.primary,
                    )
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        FilledTonalButton(
                            onClick = { onAskAi(slice) },
                            modifier = Modifier.weight(1f).testTag("ask_ai_slice_button"),
                        ) {
                            Text(stringResource(R.string.action_ask_ai_slice), maxLines = 1)
                        }
                        OutlinedButton(
                            onClick = { onCopy(slice) },
                            modifier = Modifier.testTag("copy_slice_button"),
                        ) {
                            Text("Copy")
                        }
                    }
                    LazyColumn(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        itemsIndexed(slice.args, key = { idx, arg -> "${idx}_${arg.first}" }) { _, (k, v) ->
                            Text(
                                text = "$k: $v",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                }
            }
        }
    }
}

private fun Double.format2(): String = String.format(Locale.US, "%.2f", this)
private fun Float.format1(): String = String.format(Locale.US, "%.1f", this)
