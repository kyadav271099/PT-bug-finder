package com.perfetto.ptbugfinder.ui.screens

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Share
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.perfetto.ptbugfinder.R
import com.perfetto.ptbugfinder.ui.BugFindingUi
import com.perfetto.ptbugfinder.ui.MainUiState
import com.perfetto.ptbugfinder.ui.theme.PtSemanticColors
import java.util.Locale

private val BUG_CATEGORIES = listOf(
    "ANR", "Jank", "Binder", "IO", "Memory", "Startup", "Crash", "CPU",
)

@Composable
fun BugFinderScreen(
    state: MainUiState,
    onRescan: () -> Unit,
    onOpenAppPicker: () -> Unit,
    onExportAllAppsTxt: () -> Unit,
    onCopyAllAppsTxt: () -> Unit,
    onExportSelectedAppTxt: () -> Unit,
    onShareAllAppsTxt: () -> Unit,
    onSeverityFilter: (String?) -> Unit,
    onCategoryFilter: (String?) -> Unit,
    onJumpToBug: (BugFindingUi) -> Unit,
    onCopyBug: (BugFindingUi) -> Unit,
    onAiDeepFix: (BugFindingUi) -> Unit,
    modifier: Modifier = Modifier,
) {
    val report = state.report
    val hasTrace = state.summary != null && state.traceHandle > 0L
    val filtered = report.findings.filter { f ->
        val sevOk = state.severityFilter == null || f.severity.equals(state.severityFilter, ignoreCase = true)
        val catOk = state.categoryFilter == null || f.category.contains(state.categoryFilter, ignoreCase = true)
        sevOk && catOk
    }

    val scoreColor = when {
        report.healthScore >= 85 -> PtSemanticColors.Healthy
        report.healthScore >= 60 -> PtSemanticColors.Medium
        else -> PtSemanticColors.Critical
    }

    LazyColumn(
        modifier = modifier
            .fillMaxSize()
            .padding(horizontal = 16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        if (state.summary != null || state.processes.isNotEmpty()) {
            item(key = "target_app_bar") {
                Spacer(Modifier.padding(top = 8.dp))
                TargetAppPickerBar(
                    selectedProcess = state.selectedProcess,
                    totalProcessCount = state.processes.size,
                    androidAppCount = state.processes.count { it.isAndroidApp },
                    onClick = onOpenAppPicker,
                    modifier = Modifier.fillMaxWidth(),
                )
            }
        }

        item(key = "health_score") {
            if (state.summary == null && state.processes.isEmpty()) {
                Spacer(Modifier.padding(top = 8.dp))
            }
            Card(
                colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainer),
                elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
                border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
                modifier = Modifier.fillMaxWidth().testTag("health_score_card"),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth().padding(18.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        Text("App Health Score", style = MaterialTheme.typography.titleMedium)
                        Text(
                            text = "${report.criticalCount} Critical · ${report.highCount} High · ${report.mediumCount} Med · ${report.lowCount} Low",
                            style = MaterialTheme.typography.labelMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text(
                            text = "${report.healthScore}",
                            style = MaterialTheme.typography.headlineMedium,
                            fontWeight = FontWeight.Bold,
                            color = scoreColor,
                        )
                        Text("/100", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        IconButton(
                            onClick = onRescan,
                            modifier = Modifier.testTag("rescan_bugs_button"),
                        ) {
                            Icon(Icons.Filled.Refresh, contentDescription = "Rescan bugs")
                        }
                    }
                }
            }
        }

        item(key = "plain_text_export_actions") {
            Card(
                colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainer),
                elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
                border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
                modifier = Modifier.fillMaxWidth().testTag("bug_export_actions_card"),
            ) {
                Column(
                    modifier = Modifier.padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        text = "Plain-Text Bug Reports",
                        style = MaterialTheme.typography.titleSmall,
                        color = MaterialTheme.colorScheme.primary,
                    )
                    Button(
                        onClick = onExportAllAppsTxt,
                        enabled = hasTrace,
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 48.dp)
                            .testTag("export_all_apps_txt_button"),
                    ) {
                        Text("Export All Apps Bugs (.txt)", maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                    FilledTonalButton(
                        onClick = onCopyAllAppsTxt,
                        enabled = hasTrace,
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 48.dp)
                            .testTag("copy_all_apps_txt_button"),
                    ) {
                        Text("Copy All Apps Bugs (Text)", maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                    OutlinedButton(
                        onClick = onShareAllAppsTxt,
                        enabled = hasTrace,
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 48.dp)
                            .testTag("share_bugs_txt_button"),
                    ) {
                        Icon(Icons.Filled.Share, contentDescription = "Share Bugs (.txt)")
                        Spacer(Modifier.width(6.dp))
                        Text("Share Bugs (.txt)", maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                    OutlinedButton(
                        onClick = onExportSelectedAppTxt,
                        enabled = hasTrace,
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 48.dp)
                            .testTag("export_selected_app_txt_button"),
                    ) {
                        val pkgSuffix = state.selectedProcess?.primaryLabel?.let { " — $it" }.orEmpty()
                        Text(
                            text = "Export Selected App Bugs (.txt)$pkgSuffix",
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
        }

        if (report.improvements.isNotEmpty()) {
            item(key = "top_improvements") {
                // Opaque flat container color avoids Adreno HWUI alpha-blend & shadow shader churn.
                Card(
                    colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.secondaryContainer),
                    elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
                    modifier = Modifier.fillMaxWidth().testTag("top_improvements_card"),
                ) {
                    Column(
                        modifier = Modifier.padding(16.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(
                            text = "Top App Improvements",
                            style = MaterialTheme.typography.titleMedium,
                            color = MaterialTheme.colorScheme.onSecondaryContainer,
                        )
                        report.improvements.take(5).forEach { imp ->
                            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                Text(
                                    text = "#${imp.rank} ${imp.title} (${imp.findingCount}× · ${String.format(Locale.US, "%.1f", imp.totalImpactMs)} ms)",
                                    style = MaterialTheme.typography.titleSmall,
                                    color = MaterialTheme.colorScheme.onSecondaryContainer,
                                )
                                Text(
                                    text = imp.action,
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }
                    }
                }
            }
        }

        item(key = "sev_filters") {
            Row(
                modifier = Modifier.horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                listOf(null to "All", "Critical" to "Critical", "High" to "High", "Medium" to "Medium", "Low" to "Low").forEach { (key, label) ->
                    FilterChip(
                        selected = state.severityFilter == key,
                        onClick = { onSeverityFilter(key) },
                        label = { Text(label) },
                        modifier = Modifier.testTag("sev_filter_${label.lowercase(Locale.US)}"),
                    )
                }
            }
        }

        item(key = "cat_filters") {
            Row(
                modifier = Modifier.horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                FilterChip(
                    selected = state.categoryFilter == null,
                    onClick = { onCategoryFilter(null) },
                    label = { Text("All Categories") },
                )
                BUG_CATEGORIES.forEach { cat ->
                    FilterChip(
                        selected = state.categoryFilter == cat,
                        onClick = { onCategoryFilter(if (state.categoryFilter == cat) null else cat) },
                        label = { Text(cat) },
                    )
                }
            }
        }

        if (filtered.isEmpty()) {
            item(key = "empty_findings") {
                Card(
                    colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLow),
                    elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Text(
                        text = if (state.summary == null) {
                            "Open a .perfetto-trace file to scan automatically for ANRs, jank, slow Binder IPC, memory limits, crashes, and startup bottlenecks."
                        } else {
                            "No findings match the current filter."
                        },
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.padding(20.dp),
                    )
                }
            }
        } else {
            items(filtered, key = { it.id }) { bug ->
                BugFindingCard(
                    bug = bug,
                    onJump = { onJumpToBug(bug) },
                    onCopy = { onCopyBug(bug) },
                    onAiFix = { onAiDeepFix(bug) },
                )
            }
        }

        item(key = "bottom_spacer") { Spacer(Modifier.padding(bottom = 16.dp)) }
    }
}

@Composable
private fun BugFindingCard(
    bug: BugFindingUi,
    onJump: () -> Unit,
    onCopy: () -> Unit,
    onAiFix: () -> Unit,
) {
    val badgeColor: Color = when (bug.severity) {
        "Critical" -> PtSemanticColors.Critical
        "High" -> PtSemanticColors.High
        "Medium" -> PtSemanticColors.Medium
        else -> PtSemanticColors.Low
    }

    Card(
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLow),
        elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
        modifier = Modifier.fillMaxWidth().testTag("bug_card_${bug.id}"),
    ) {
        Column(
            modifier = Modifier.padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Surface(
                    color = MaterialTheme.colorScheme.surfaceContainerHighest,
                    shape = MaterialTheme.shapes.small,
                    tonalElevation = 0.dp,
                    shadowElevation = 0.dp,
                ) {
                    Text(
                        text = "${bug.severity.uppercase(Locale.US)} · ${bug.category}",
                        color = badgeColor,
                        style = MaterialTheme.typography.labelSmall,
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp),
                    )
                }
                Text(
                    text = String.format(Locale.US, "%.2f ms @ %.1f ms", bug.durNs / 1_000_000.0, bug.tsNs / 1_000_000.0),
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }

            Text(bug.title, style = MaterialTheme.typography.titleSmall)
            Text(
                text = "Thread: ${bug.threadName} (tid=${bug.tid}) — ${bug.rootCause}",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Text(
                text = "Fix: ${bug.improvementAction}",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.primary,
            )

            Row(
                modifier = Modifier.fillMaxWidth().padding(top = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                FilledTonalButton(
                    onClick = onJump,
                    modifier = Modifier.weight(1f).heightIn(min = 48.dp),
                ) {
                    Text(stringResource(R.string.action_jump_timeline), maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
                OutlinedButton(
                    onClick = onCopy,
                    modifier = Modifier.heightIn(min = 48.dp),
                ) {
                    Text("Copy")
                }
                OutlinedButton(
                    onClick = onAiFix,
                    modifier = Modifier.heightIn(min = 48.dp),
                ) {
                    Text("AI Fix")
                }
            }
        }
    }
}
