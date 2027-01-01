package com.perfetto.ptbugfinder.ui.screens

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import com.perfetto.ptbugfinder.R
import com.perfetto.ptbugfinder.ui.ExportFormatSpec
import com.perfetto.ptbugfinder.ui.MainUiState

private val FlatCardShape = RoundedCornerShape(8.dp)

@Composable
fun SqlPivotScreen(
    state: MainUiState,
    onSqlChanged: (String) -> Unit,
    onRunSql: () -> Unit,
    onRunPreset: (String) -> Unit,
    onNlToSql: (String) -> Unit,
    onPivotGroupChange: (String) -> Unit,
    onPivotSortChange: (String) -> Unit,
    onRunPivot: () -> Unit,
    onCopyCsv: (String) -> Unit,
    onExport: (ExportFormatSpec, String) -> Unit,
    modifier: Modifier = Modifier,
) {
    var showPivot by remember { mutableStateOf(false) }

    Column(
        modifier = modifier
            .fillMaxSize()
            .padding(horizontal = 16.dp, vertical = 10.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            FilterChip(selected = !showPivot, onClick = { showPivot = false }, label = { Text("PerfettoSQL") })
            FilterChip(
                selected = showPivot,
                onClick = {
                    showPivot = true
                    if (state.pivotRows.isEmpty() && state.traceHandle > 0L) onRunPivot()
                },
                label = { Text("Pivot Table") },
            )
            Spacer(Modifier.weight(1f))
            OutlinedButton(onClick = { onCopyCsv(if (showPivot) "pivot" else "sql") }) {
                Text("Copy CSV")
            }
        }

        if (!showPivot) {
            Row(
                modifier = Modifier.horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                listOf(
                    "top_slices" to "Top Slices",
                    "jank_frames" to "Jank Frames",
                    "slow_binders" to "Slow Binders",
                    "errors" to "Crash / Errors",
                    "tracks" to "Tracks",
                ).forEach { (id, label) ->
                    FilterChip(
                        selected = false,
                        onClick = { onRunPreset(id) },
                        label = { Text(label) },
                        modifier = Modifier.testTag("sql_preset_$id"),
                    )
                }
            }

            OutlinedTextField(
                value = state.sqlText,
                onValueChange = onSqlChanged,
                label = { Text("PerfettoSQL query or natural-language question") },
                textStyle = MaterialTheme.typography.labelMedium.copy(fontFamily = FontFamily.Monospace),
                minLines = 3,
                maxLines = 5,
                modifier = Modifier.fillMaxWidth().testTag("sql_editor_input"),
            )

            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(
                    onClick = onRunSql,
                    enabled = !state.isRunningSql,
                    modifier = Modifier.testTag("run_sql_button"),
                ) {
                    Text(if (state.isRunningSql) "Running…" else stringResource(R.string.action_run_sql))
                }
                FilledTonalButton(
                    onClick = { onNlToSql(state.sqlText) },
                    modifier = Modifier.testTag("nl_to_sql_button"),
                ) {
                    Text(stringResource(R.string.action_nl_to_sql))
                }
                OutlinedButton(onClick = { onExport(ExportFormatSpec.CSV, "sql") }) {
                    Text("CSV")
                }
            }

            state.sqlResult.error?.let { err ->
                Text(err, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall)
            }

            if (state.sqlResult.columns.isNotEmpty()) {
                Text(
                    text = "${state.sqlResult.rowCount} rows in ${String.format(java.util.Locale.US, "%.2f", state.sqlResult.elapsedMs)} ms" +
                        if (state.sqlResult.truncated) " (truncated)" else "",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                LazyColumn(
                    modifier = Modifier.weight(1f).fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    item(key = "sql_hdr", contentType = "hdr") {
                        Card(
                            shape = FlatCardShape,
                            elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
                            colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerHigh),
                        ) {
                            Text(
                                text = state.sqlResult.columns.joinToString(" | "),
                                style = MaterialTheme.typography.labelMedium,
                                modifier = Modifier
                                    .horizontalScroll(rememberScrollState())
                                    .padding(horizontal = 10.dp, vertical = 8.dp),
                            )
                        }
                    }
                    items(state.sqlResult.rows) { row ->
                        Text(
                            text = row.joinToString(" | "),
                            style = MaterialTheme.typography.labelSmall,
                            fontFamily = FontFamily.Monospace,
                            modifier = Modifier
                                .fillMaxWidth()
                                .horizontalScroll(rememberScrollState())
                                .padding(horizontal = 10.dp, vertical = 4.dp),
                        )
                    }
                }
            }
        } else {
            Row(
                modifier = Modifier.horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                listOf("slice", "thread", "process", "category").forEach { g ->
                    FilterChip(
                        selected = state.pivotGroupBy == g,
                        onClick = {
                            onPivotGroupChange(g)
                            onRunPivot()
                        },
                        label = { Text("By $g") },
                    )
                }
                Spacer(Modifier.width(8.dp))
                listOf("sum", "max", "p95", "count").forEach { s ->
                    FilterChip(
                        selected = state.pivotSortBy == s,
                        onClick = {
                            onPivotSortChange(s)
                            onRunPivot()
                        },
                        label = { Text("Sort $s") },
                    )
                }
            }

            LazyColumn(
                modifier = Modifier.weight(1f).fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                items(
                    items = state.pivotRows,
                    key = { it.groupKey },
                    contentType = { "pivot_row" },
                ) { row ->
                    Card(
                        shape = FlatCardShape,
                        elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
                        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLow),
                    ) {
                        Column(modifier = Modifier.fillMaxWidth().padding(12.dp)) {
                            Text(row.groupKey, style = MaterialTheme.typography.titleSmall, maxLines = 1)
                            Text(
                                text = "n=${row.count} · sum=${String.format(java.util.Locale.US, "%.2f", row.sumDurMs)}ms · max=${String.format(java.util.Locale.US, "%.2f", row.maxDurMs)}ms · p95=${String.format(java.util.Locale.US, "%.2f", row.p95DurMs)}ms",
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
