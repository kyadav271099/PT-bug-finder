package com.perfetto.ptbugfinder.ui.screens

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.background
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
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Menu
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import com.perfetto.ptbugfinder.R
import com.perfetto.ptbugfinder.ui.MainUiState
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
    onSelectProcess: (Long?) -> Unit,
    onAskAiSlice: (SliceDetailUi) -> Unit,
    onCopySlice: (SliceDetailUi) -> Unit,
    modifier: Modifier = Modifier,
) {
    Column(modifier = modifier.fillMaxSize()) {
        // Compact flat control ribbon matching ui.perfetto.dev ergonomics (avoids HWUI shadow shaders).
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(MaterialTheme.colorScheme.surfaceContainerLow)
                .horizontalScroll(rememberScrollState())
                .padding(horizontal = 8.dp, vertical = 4.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            IconButton(
                onClick = onToggleSidebar,
                modifier = Modifier.testTag("toggle_sidebar_button"),
            ) {
                Icon(Icons.Filled.Menu, contentDescription = "Toggle track sidebar")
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
                AnimatedVisibility(visible = state.trackSidebarVisible && isExpanded) {
                    TrackSidebarPane(
                        state = state,
                        onSelectProcess = onSelectProcess,
                        modifier = Modifier
                            .width(220.dp)
                            .fillMaxHeight(),
                    )
                }

                Box(modifier = Modifier.weight(1f).fillMaxHeight()) {
                    VulkanTimelineSurfaceView(
                        modifier = Modifier.fillMaxSize(),
                        onSurfaceReady = onSurfaceReady,
                        onTapHitTest = onHitTest,
                        onViewportChanged = onViewportChanged,
                    )
                }

                if (isExpanded) {
                    SliceDetailsPane(
                        slice = state.selectedSlice,
                        areaSummary = state.areaSummaryText,
                        onAskAi = onAskAiSlice,
                        onCopy = onCopySlice,
                        modifier = Modifier
                            .width(300.dp)
                            .fillMaxHeight(),
                    )
                }
            }

            if (!isExpanded) {
                state.selectedSlice?.let { slice ->
                    SliceDetailsPane(
                        slice = slice,
                        areaSummary = state.areaSummaryText,
                        onAskAi = onAskAiSlice,
                        onCopy = onCopySlice,
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(210.dp),
                    )
                }
            }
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
    modifier: Modifier = Modifier,
) {
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerLow,
        tonalElevation = 0.dp,
        shadowElevation = 0.dp,
        modifier = modifier,
    ) {
        Column(modifier = Modifier.fillMaxSize().padding(10.dp)) {
            Text("Target App / Processes", style = MaterialTheme.typography.titleSmall)
            Spacer(Modifier.height(6.dp))
            LazyColumn(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                item(key = "proc_all") {
                    FilterChip(
                        selected = state.selectedUpid == null,
                        onClick = { onSelectProcess(null) },
                        label = { Text("All processes") },
                        modifier = Modifier.fillMaxWidth().testTag("proc_all_chip"),
                    )
                }
                items(state.processes, key = { it.upid }) { proc ->
                    FilterChip(
                        selected = state.selectedUpid == proc.upid,
                        onClick = { onSelectProcess(proc.upid) },
                        label = {
                            Column {
                                Text(proc.name.ifEmpty { "pid:${proc.pid}" }, maxLines = 1, style = MaterialTheme.typography.bodySmall)
                                Text("PID ${proc.pid} · ${proc.sliceCount} slices", style = MaterialTheme.typography.labelSmall)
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
    modifier: Modifier = Modifier,
) {
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainer,
        tonalElevation = 0.dp,
        shadowElevation = 0.dp,
        modifier = modifier,
    ) {
        Column(
            modifier = Modifier.fillMaxSize().padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (slice == null) {
                Text("Inspector", style = MaterialTheme.typography.titleSmall)
                Text(
                    text = areaSummary ?: "Tap any slice on the Vulkan timeline to inspect args, duration, thread state, and ask AI for fixes.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            } else {
                Text(slice.name, style = MaterialTheme.typography.titleSmall, maxLines = 2)
                Text(
                    text = "${slice.processName} · ${slice.threadName} (tid=${slice.tid})",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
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

private fun Double.format2(): String = String.format(Locale.US, "%.2f", this)
private fun Float.format1(): String = String.format(Locale.US, "%.1f", this)
