package com.perfetto.ptbugfinder.ui.screens

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.layout.boundsInRoot
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.perfetto.ptbugfinder.ui.MainUiState
import java.util.Locale

private val FLAME_SOURCES = listOf(
    "slice" to "Wall",
    "cpu" to "CPU",
    "heap_size" to "Heap Size",
    "heap_count" to "Object Count",
    "dominated" to "Dominated Size",
)

private val FlatCardShape = RoundedCornerShape(8.dp)

/**
 * Pure Compose overlay for Flamegraph mode.
 *
 * Does NOT instantiate its own `VulkanTimelineSurfaceView` — the middle region stays completely
 * transparent so the single permanent Vulkan `SurfaceView` mounted in `MainActivity` renders the
 * live flamegraph at 120 FPS with zero swapchain rebuilds.
 */
@Composable
fun FlamegraphInfoScreen(
    state: MainUiState,
    onSelectSource: (String) -> Unit,
    onPivotQueryChange: (String) -> Unit,
    onApplyPivot: () -> Unit,
    onFilterFocusChanged: (Boolean) -> Unit = {},
    onCanvasRectChanged: (left: Int, top: Int, right: Int, bottom: Int) -> Unit = { _, _, _, _ -> },
    modifier: Modifier = Modifier,
) {
    var infoExpanded by remember { mutableStateOf(false) }

    Column(modifier = modifier.fillMaxSize()) {
        // Compact flat top Flamegraph toolbar (opaque over top edge; zero elevation/shadow).
        Surface(
            color = MaterialTheme.colorScheme.surfaceContainer,
            shape = FlatCardShape,
            tonalElevation = 0.dp,
            shadowElevation = 0.dp,
            border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 8.dp, vertical = 6.dp)
                .testTag("flamegraph_toolbar"),
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 10.dp, vertical = 8.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Row(
                    modifier = Modifier.horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    FLAME_SOURCES.forEach { (id, label) ->
                        FilterChip(
                            selected = state.flameSource == id,
                            onClick = { onSelectSource(id) },
                            label = { Text(label, maxLines = 1) },
                            shape = FlatCardShape,
                            modifier = Modifier
                                .heightIn(min = 48.dp)
                                .testTag("flame_src_$id"),
                        )
                    }
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    OutlinedTextField(
                        value = state.flamePivotQuery,
                        onValueChange = onPivotQueryChange,
                        placeholder = { Text("Search or P:pivot symbol", maxLines = 1) },
                        singleLine = true,
                        shape = FlatCardShape,
                        modifier = Modifier
                            .weight(1f)
                            .onFocusChanged { onFilterFocusChanged(it.isFocused) }
                            .testTag("flame_pivot_input"),
                    )
                    FilledTonalButton(
                        onClick = onApplyPivot,
                        shape = FlatCardShape,
                        modifier = Modifier
                            .heightIn(min = 48.dp)
                            .testTag("flame_apply_pivot_button"),
                    ) {
                        Text("Apply", maxLines = 1)
                    }
                }
            }
        }

        // Completely transparent viewport slot revealing the permanent Vulkan SurfaceView beneath.
        Spacer(
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth()
                .onGloballyPositioned { coords ->
                    val b = coords.boundsInRoot()
                    onCanvasRectChanged(b.left.toInt(), b.top.toInt(), b.right.toInt(), b.bottom.toInt())
                },
        )

        // Collapsible flat Trace Info & Top Hotspots card pinned at the bottom.
        Card(
            colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainer),
            shape = FlatCardShape,
            elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
            border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 8.dp, vertical = 6.dp)
                .testTag("flamegraph_info_card"),
        ) {
            Column(modifier = Modifier.fillMaxWidth()) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 48.dp)
                        .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                        .clickable { infoExpanded = !infoExpanded }
                        .padding(horizontal = 12.dp, vertical = 6.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = "Trace Info & Hotspots",
                            style = MaterialTheme.typography.titleSmall,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = "Nodes: ${state.flameNodeCount} · Total: ${String.format(Locale.US, "%.1f", state.flameTotalValue)} ${state.flameUnit} · Page: ${state.runtimePageBytes} B",
                            style = MaterialTheme.typography.labelSmall,
                            fontFamily = FontFamily.Monospace,
                            color = MaterialTheme.colorScheme.primary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    Icon(
                        imageVector = if (infoExpanded) Icons.Filled.KeyboardArrowDown else Icons.Filled.KeyboardArrowUp,
                        contentDescription = if (infoExpanded) "Collapse trace info" else "Expand trace info",
                        tint = MaterialTheme.colorScheme.onSurface,
                    )
                }

                if (infoExpanded) {
                    HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                    LazyColumn(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(max = 260.dp)
                            .padding(horizontal = 12.dp, vertical = 8.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        item(key = "trace_stats", contentType = "stats") {
                            val s = state.summary
                            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                                if (s != null) {
                                    Text(
                                        text = "Format: ${s.format} · Size: ${String.format(Locale.US, "%.2f", s.fileSizeBytes / (1024.0 * 1024.0))} MB · Duration: ${String.format(Locale.US, "%.1f", s.durationMs)} ms",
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
                                    Text(
                                        text = "No trace loaded yet.",
                                        style = MaterialTheme.typography.bodySmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                            }
                        }

                        if (state.flameTopHotspots.isNotEmpty()) {
                            item(key = "hotspots_hdr", contentType = "hdr") {
                                Text(
                                    text = "Top Hotspots (Self)",
                                    style = MaterialTheme.typography.titleSmall,
                                    modifier = Modifier.padding(top = 4.dp),
                                )
                            }
                            items(
                                items = state.flameTopHotspots,
                                key = { (name, value) -> "${name}_$value" },
                                contentType = { "hotspot" },
                            ) { (name, value) ->
                                Surface(
                                    color = MaterialTheme.colorScheme.surfaceContainerLow,
                                    shape = FlatCardShape,
                                    tonalElevation = 0.dp,
                                    shadowElevation = 0.dp,
                                    border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
                                    modifier = Modifier.fillMaxWidth(),
                                ) {
                                    Row(
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .padding(horizontal = 10.dp, vertical = 8.dp),
                                        horizontalArrangement = Arrangement.SpaceBetween,
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        Text(
                                            text = name,
                                            modifier = Modifier.weight(1f),
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                            style = MaterialTheme.typography.bodySmall,
                                        )
                                        Text(
                                            text = "${String.format(Locale.US, "%.2f", value)} ${state.flameUnit}",
                                            style = MaterialTheme.typography.labelSmall,
                                            fontFamily = FontFamily.Monospace,
                                            color = MaterialTheme.colorScheme.primary,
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
}
