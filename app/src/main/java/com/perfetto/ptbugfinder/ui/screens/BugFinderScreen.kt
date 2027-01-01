package com.perfetto.ptbugfinder.ui.screens

import android.util.Log
import androidx.compose.foundation.BorderStroke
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
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Share
import androidx.compose.material3.AssistChip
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
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.perfetto.ptbugfinder.R
import com.perfetto.ptbugfinder.ui.BugFindingUi
import com.perfetto.ptbugfinder.ui.MainUiState
import com.perfetto.ptbugfinder.ui.ProcessItem
import com.perfetto.ptbugfinder.ui.theme.PtSemanticColors

private val FlatCardShape = RoundedCornerShape(8.dp)

private val BUG_CATEGORIES = listOf(
    "ANR", "Jank", "Binder", "IO", "Memory", "Startup", "Crash", "CPU",
)

private val SEVERITY_OPTIONS = listOf(
    Triple<String?, String, String>(null, "All", "sev_filter_all"),
    Triple("Critical", "Critical", "sev_filter_critical"),
    Triple("High", "High", "sev_filter_high"),
    Triple("Medium", "Medium", "sev_filter_medium"),
    Triple("Low", "Low", "sev_filter_low"),
)

@Composable
fun BugFinderScreen(
    state: MainUiState,
    onRescan: () -> Unit,
    onOpenAppPicker: () -> Unit,
    onCopySelectedAppTxt: () -> Unit,
    onExportSelectedAppTxt: () -> Unit,
    onExportAllAppsTxt: () -> Unit,
    onShareBugsTxt: () -> Unit,
    onSeverityFilter: (String?) -> Unit,
    onCategoryFilter: (String?) -> Unit,
    onJumpToBug: (BugFindingUi) -> Unit,
    onCopyBug: (BugFindingUi) -> Unit,
    onAiDeepFix: (BugFindingUi) -> Unit,
    modifier: Modifier = Modifier,
) {
    val report = state.report
    val hasTrace = state.summary != null && state.traceHandle > 0L
    val selectedProc = state.selectedProcess
    val filtered = remember(report.findings, state.severityFilter, state.categoryFilter) {
        report.findings.filter { f ->
            val sevOk = state.severityFilter == null || f.severity.equals(state.severityFilter, ignoreCase = true)
            val catOk = state.categoryFilter == null || f.category.contains(state.categoryFilter, ignoreCase = true)
            sevOk && catOk
        }
    }
    val expandedIds = remember(state.selectedUpid, state.traceHandle) {
        mutableStateMapOf<String, Boolean>()
    }

    val scoreColor = remember(report.healthScore) {
        when {
            report.healthScore >= 85 -> PtSemanticColors.Healthy
            report.healthScore >= 60 -> PtSemanticColors.Medium
            else -> PtSemanticColors.Critical
        }
    }

    LazyColumn(
        modifier = modifier
            .fillMaxSize()
            .padding(horizontal = 16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        if (state.summary != null || state.processes.isNotEmpty()) {
            item(key = "scanning_app_header", contentType = "app_header") {
                Spacer(Modifier.padding(top = 8.dp))
                ScanningAppHeaderBanner(
                    selectedProcess = selectedProc,
                    onSwitchApp = onOpenAppPicker,
                )
            }
        }

        item(key = "health_score", contentType = "health_score") {
            if (state.summary == null && state.processes.isEmpty()) {
                Spacer(Modifier.padding(top = 8.dp))
            }
            Card(
                colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainer),
                shape = FlatCardShape,
                elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
                border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
                modifier = Modifier.fillMaxWidth().testTag("health_score_card"),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth().padding(16.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        Text(
                            text = if (state.isScanningBugs) "Scanning Bugs…" else "App Health Score",
                            style = MaterialTheme.typography.titleMedium,
                        )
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

        item(key = "plain_text_export_actions", contentType = "export_actions") {
            Card(
                colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainer),
                shape = FlatCardShape,
                elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
                border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
                modifier = Modifier.fillMaxWidth().testTag("bug_export_actions_card"),
            ) {
                Column(
                    modifier = Modifier.padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        text = if (selectedProc != null) {
                            "AI-Deep Single-App Report (${selectedProc.primaryLabel})"
                        } else {
                            "AI-Deep Plain-Text Bug Reports"
                        },
                        style = MaterialTheme.typography.titleSmall,
                        color = MaterialTheme.colorScheme.primary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Button(
                        onClick = {
                            Log.i(
                                "PTBugFinderUI",
                                "Copy App Bugs clicked: handle=${state.traceHandle} targetUpid=${state.selectedUpid ?: -1L}",
                            )
                            onCopySelectedAppTxt()
                        },
                        enabled = hasTrace && !state.isExporting,
                        shape = FlatCardShape,
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 48.dp)
                            .testTag("copy_selected_app_txt_button"),
                    ) {
                        Text(
                            text = if (state.isExporting) "Exporting…" else "Copy App Bugs (AI Detailed .txt)",
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        FilledTonalButton(
                            onClick = {
                                Log.i(
                                    "PTBugFinderUI",
                                    "Save App Bugs clicked: handle=${state.traceHandle} targetUpid=${state.selectedUpid ?: -1L}",
                                )
                                onExportSelectedAppTxt()
                            },
                            enabled = hasTrace && !state.isExporting,
                            shape = FlatCardShape,
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 48.dp)
                                .testTag("export_selected_app_txt_button"),
                        ) {
                            Text("Save App Bugs (.txt)", maxLines = 1, overflow = TextOverflow.Ellipsis)
                        }
                        OutlinedButton(
                            onClick = {
                                Log.i(
                                    "PTBugFinderUI",
                                    "Share Bugs clicked: handle=${state.traceHandle} targetUpid=${state.selectedUpid ?: -1L}",
                                )
                                onShareBugsTxt()
                            },
                            enabled = hasTrace && !state.isExporting,
                            shape = FlatCardShape,
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 48.dp)
                                .testTag("share_bugs_txt_button"),
                        ) {
                            Icon(Icons.Filled.Share, contentDescription = null)
                            Spacer(Modifier.width(6.dp))
                            Text("Share (.txt)", maxLines = 1, overflow = TextOverflow.Ellipsis)
                        }
                    }
                    OutlinedButton(
                        onClick = {
                            Log.i(
                                "PTBugFinderUI",
                                "Export All Apps clicked: handle=${state.traceHandle}",
                            )
                            onExportAllAppsTxt()
                        },
                        enabled = hasTrace && !state.isExporting,
                        shape = FlatCardShape,
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 48.dp)
                            .testTag("export_all_apps_txt_button"),
                    ) {
                        Text("Export All Apps (.txt)", maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                }
            }
        }

        if (report.improvements.isNotEmpty()) {
            item(key = "top_improvements", contentType = "improvements") {
                Card(
                    colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.secondaryContainer),
                    shape = FlatCardShape,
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
                            Text(
                                text = imp.formattedHeader.ifEmpty {
                                    "#${imp.rank} ${imp.title} (${imp.findingCount}×)"
                                },
                                style = MaterialTheme.typography.titleSmall,
                                color = MaterialTheme.colorScheme.onSecondaryContainer,
                                maxLines = 2,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = imp.action,
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                maxLines = 3,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }
            }
        }

        item(key = "sev_filters", contentType = "filter_row") {
            Row(
                modifier = Modifier.horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                SEVERITY_OPTIONS.forEach { (key, label, tag) ->
                    FilterChip(
                        selected = state.severityFilter == key,
                        onClick = { onSeverityFilter(key) },
                        shape = FlatCardShape,
                        label = { Text(label) },
                        modifier = Modifier
                            .heightIn(min = 48.dp)
                            .testTag(tag),
                    )
                }
            }
        }

        item(key = "cat_filters", contentType = "filter_row") {
            Row(
                modifier = Modifier.horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                FilterChip(
                    selected = state.categoryFilter == null,
                    onClick = { onCategoryFilter(null) },
                    shape = FlatCardShape,
                    label = { Text("All Categories") },
                    modifier = Modifier.heightIn(min = 48.dp),
                )
                BUG_CATEGORIES.forEach { cat ->
                    FilterChip(
                        selected = state.categoryFilter == cat,
                        onClick = { onCategoryFilter(if (state.categoryFilter == cat) null else cat) },
                        shape = FlatCardShape,
                        label = { Text(cat) },
                        modifier = Modifier.heightIn(min = 48.dp),
                    )
                }
            }
        }

        if (filtered.isEmpty()) {
            item(key = "empty_findings", contentType = "empty") {
                Card(
                    colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLow),
                    shape = FlatCardShape,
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
            items(
                items = filtered,
                key = { it.id },
                contentType = { "bug_card" },
            ) { bug ->
                val isExpanded = expandedIds[bug.id] == true
                val onToggle = remember(bug.id, expandedIds) {
                    { expandedIds[bug.id] = expandedIds[bug.id] != true }
                }
                val onJump = remember(bug, onJumpToBug) { { onJumpToBug(bug) } }
                val onCopy = remember(bug, onCopyBug) { { onCopyBug(bug) } }
                val onAiFix = remember(bug, onAiDeepFix) { { onAiDeepFix(bug) } }
                BugFindingCard(
                    bug = bug,
                    expanded = isExpanded,
                    onToggleExpand = onToggle,
                    onJump = onJump,
                    onCopy = onCopy,
                    onAiFix = onAiFix,
                )
            }
        }

        item(key = "bottom_spacer", contentType = "spacer") {
            Spacer(Modifier.padding(bottom = 16.dp))
        }
    }
}

@Composable
private fun ScanningAppHeaderBanner(
    selectedProcess: ProcessItem?,
    onSwitchApp: () -> Unit,
) {
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainer,
        shape = FlatCardShape,
        tonalElevation = 0.dp,
        shadowElevation = 0.dp,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
        modifier = Modifier
            .fillMaxWidth()
            .testTag("bugs_scanning_app_banner"),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(start = 12.dp, end = 8.dp, top = 6.dp, bottom = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Text(
                    text = if (selectedProcess != null) {
                        "Scanning: ${selectedProcess.primaryLabel} (PID ${selectedProcess.pid})"
                    } else {
                        "Scanning: All Android Apps"
                    },
                    style = MaterialTheme.typography.titleSmall,
                    fontFamily = if (selectedProcess?.isAndroidApp == true) FontFamily.Monospace else FontFamily.Default,
                    fontWeight = FontWeight.SemiBold,
                    color = MaterialTheme.colorScheme.onSurface,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = if (selectedProcess != null) {
                        "Strict single-app scope · ${selectedProcess.sliceCount} slices · ${selectedProcess.frameCount} frames"
                    } else {
                        "Tap Switch App to isolate one package for AI-deep reports"
                    },
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            AssistChip(
                onClick = onSwitchApp,
                shape = FlatCardShape,
                label = { Text("Switch App", maxLines = 1) },
                modifier = Modifier
                    .heightIn(min = 48.dp)
                    .testTag("bugs_switch_app_chip"),
            )
        }
    }
}

/**
 * Lean 2-level bug card: a single `Column` with one header `Row` (fixed-size severity badge,
 * pre-formatted Rust timing string, expand chevron), flat `Text` lines, and one action `Row`.
 * Zero `String.format` or locale casing runs during composition.
 */
@Composable
private fun BugFindingCard(
    bug: BugFindingUi,
    expanded: Boolean,
    onToggleExpand: () -> Unit,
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
    val badgeText = bug.badgeLabel.ifEmpty { "${bug.severity} · ${bug.category}" }
    val timingText = bug.formattedDur.ifEmpty { bug.formattedTime }
    val subtitleText = bug.shortSubtitle.ifEmpty {
        "Thread: ${bug.threadName} (tid=${bug.tid}) — ${bug.rootCause}"
    }

    Card(
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLow),
        shape = FlatCardShape,
        elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onToggleExpand)
            .testTag("bug_card_${bug.id}"),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Surface(
                    color = MaterialTheme.colorScheme.surfaceContainerHighest,
                    shape = FlatCardShape,
                    tonalElevation = 0.dp,
                    shadowElevation = 0.dp,
                    modifier = Modifier.widthIn(min = 72.dp, max = 180.dp),
                ) {
                    Text(
                        text = badgeText,
                        color = badgeColor,
                        style = MaterialTheme.typography.labelSmall,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp),
                    )
                }
                Text(
                    text = timingText,
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                Icon(
                    imageVector = if (expanded) Icons.Filled.KeyboardArrowUp else Icons.Filled.KeyboardArrowDown,
                    contentDescription = if (expanded) "Collapse bug details" else "Expand bug details",
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }

            Text(
                text = bug.title,
                style = MaterialTheme.typography.titleSmall,
                maxLines = if (expanded) 4 else 2,
                overflow = TextOverflow.Ellipsis,
                softWrap = true,
            )
            Text(
                text = subtitleText,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = if (expanded) 10 else 2,
                overflow = TextOverflow.Ellipsis,
                softWrap = true,
            )

            if (expanded) {
                HorizontalDivider(
                    color = MaterialTheme.colorScheme.outlineVariant,
                    modifier = Modifier.padding(vertical = 4.dp),
                )
                if (bug.evidenceSummary.isNotBlank()) {
                    Text(
                        text = "Call Chain / Evidence",
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Text(
                        text = bug.evidenceSummary,
                        style = MaterialTheme.typography.bodySmall,
                        fontFamily = FontFamily.Monospace,
                        color = MaterialTheme.colorScheme.onSurface,
                        softWrap = true,
                    )
                }
                Text(
                    text = "Thread State / Context",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Text(
                    text = bug.expandedContextLabel.ifEmpty {
                        "${bug.threadName} (tid=${bug.tid}) · ${bug.formattedTime}"
                    },
                    style = MaterialTheme.typography.bodySmall,
                    fontFamily = FontFamily.Monospace,
                    color = MaterialTheme.colorScheme.onSurface,
                    softWrap = true,
                )
                Text(
                    text = "Fix Action",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Text(
                    text = bug.improvementAction,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.primary,
                    softWrap = true,
                )
            } else {
                Text(
                    text = "Fix: ${bug.improvementAction}",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.primary,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                    softWrap = true,
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth().padding(top = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                FilledTonalButton(
                    onClick = onJump,
                    shape = FlatCardShape,
                    modifier = Modifier.weight(1f).heightIn(min = 48.dp),
                ) {
                    Text(stringResource(R.string.action_jump_timeline), maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
                OutlinedButton(
                    onClick = onCopy,
                    shape = FlatCardShape,
                    modifier = Modifier.heightIn(min = 48.dp),
                ) {
                    Text("Copy", maxLines = 1)
                }
                OutlinedButton(
                    onClick = onAiFix,
                    shape = FlatCardShape,
                    modifier = Modifier.heightIn(min = 48.dp),
                ) {
                    Text("AI Fix", maxLines = 1)
                }
            }
        }
    }
}
