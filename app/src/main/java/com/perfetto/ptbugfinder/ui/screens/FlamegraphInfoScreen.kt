package com.perfetto.ptbugfinder.ui.screens

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import com.perfetto.ptbugfinder.ui.MainUiState
import com.perfetto.ptbugfinder.ui.components.VulkanTimelineSurfaceView

private val FLAME_SOURCES = listOf(
    "slice" to "Wall",
    "cpu" to "CPU",
    "heap_size" to "Heap Size",
    "heap_count" to "Object Count",
    "dominated" to "Dominated Size",
)

@Composable
fun FlamegraphInfoScreen(
    state: MainUiState,
    onSelectSource: (String) -> Unit,
    onPivotQueryChange: (String) -> Unit,
    onApplyPivot: () -> Unit,
    onSurfaceReady: () -> Unit = {},
    modifier: Modifier = Modifier,
) {
    Column(
        modifier = modifier
            .fillMaxSize()
            .padding(horizontal = 16.dp, vertical = 10.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Row(
            modifier = Modifier.horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            FLAME_SOURCES.forEach { (id, label) ->
                FilterChip(
                    selected = state.flameSource == id,
                    onClick = { onSelectSource(id) },
                    label = { Text(label) },
                    modifier = Modifier.testTag("flame_src_$id"),
                )
            }
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            OutlinedTextField(
                value = state.flamePivotQuery,
                onValueChange = onPivotQueryChange,
                label = { Text("Search or P:pivot symbol") },
                singleLine = true,
                modifier = Modifier.weight(1f).testTag("flame_pivot_input"),
            )
            FilledTonalButton(onClick = onApplyPivot, modifier = Modifier.padding(top = 8.dp)) {
                Text("Apply")
            }
        }

        // Pure Vulkan flamegraph surface reusing NativeRendererBridge flamegraph mode.
        Card(
            colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLowest),
            elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
            modifier = Modifier.fillMaxWidth().height(260.dp),
        ) {
            VulkanTimelineSurfaceView(
                modifier = Modifier.fillMaxSize(),
                onSurfaceReady = onSurfaceReady,
            )
        }

        LazyColumn(
            modifier = Modifier.weight(1f).fillMaxWidth(),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            item {
                Card(colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLow)) {
                    Column(
                        modifier = Modifier.fillMaxWidth().padding(14.dp),
                        verticalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Text("Trace Info & Runtime Stats", style = MaterialTheme.typography.titleSmall)
                        val s = state.summary
                        if (s != null) {
                            Text(
                                text = "Format: ${s.format} · Size: ${String.format(java.util.Locale.US, "%.2f", s.fileSizeBytes / (1024.0 * 1024.0))} MB · Duration: ${String.format(java.util.Locale.US, "%.1f", s.durationMs)} ms",
                                style = MaterialTheme.typography.labelSmall,
                            )
                            Text(
                                text = "Processes: ${s.processCount} · Threads: ${s.threadCount} · Slices: ${s.sliceCount} · Sched: ${s.schedCount}",
                                style = MaterialTheme.typography.labelSmall,
                            )
                            Text(
                                text = "Frames: ${s.frameCount} · Binder: ${s.binderCount} · Logs: ${s.logCount} · Heap objs: ${s.heapObjectCount} · Lost pkts: ${s.packetsLost}",
                                style = MaterialTheme.typography.labelSmall,
                            )
                        } else {
                            Text("No trace loaded yet.", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        }
                        Text(
                            text = "Page size: ${state.runtimePageBytes} B · Flame nodes: ${state.flameNodeCount} · Total: ${String.format(java.util.Locale.US, "%.1f", state.flameTotalValue)} ${state.flameUnit}",
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.primary,
                        )
                    }
                }
            }

            if (state.flameTopHotspots.isNotEmpty()) {
                item { Text("Top Hotspots (Self)", style = MaterialTheme.typography.titleSmall) }
                items(state.flameTopHotspots) { (name, value) ->
                    Card(colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLow)) {
                        Row(
                            modifier = Modifier.fillMaxWidth().padding(12.dp),
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Text(name, modifier = Modifier.weight(1f), maxLines = 1, style = MaterialTheme.typography.bodySmall)
                            Text(
                                text = "${String.format(java.util.Locale.US, "%.2f", value)} ${state.flameUnit}",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.primary,
                            )
                        }
                    }
                }
            }
        }
    }
}
