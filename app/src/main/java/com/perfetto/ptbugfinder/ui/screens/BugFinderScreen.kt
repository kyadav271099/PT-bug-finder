package com.perfetto.ptbugfinder.ui.screens

import android.util.Log
import androidx.compose.foundation.background
import androidx.compose.foundation.border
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
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Share
import androidx.compose.material3.AssistChip
import androidx.compose.material3.Button
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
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
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.perfetto.ptbugfinder.R
import com.perfetto.ptbugfinder.ui.BugFindingUi
import com.perfetto.ptbugfinder.ui.MainUiState
import com.perfetto.ptbugfinder.ui.ProcessItem
import com.perfetto.ptbugfinder.ui.theme.PtSemanticColors

private val FlatCardShape = RoundedCornerShape(8.dp)
private val BugLabelBaseStyle = TextStyle(
    fontSize = 10.sp,
    lineHeight = 14.sp,
    fontWeight = FontWeight.Medium,
    fontFamily = FontFamily.Monospace,
)
private val BugTitleBaseStyle = TextStyle(
    fontSize = 13.sp,
    lineHeight = 18.sp,
    fontWeight = FontWeight.SemiBold,
)
private val BugBodyBaseStyle = TextStyle(
    fontSize = 12.sp,
    lineHeight = 16.sp,
    fontWeight = FontWeight.Normal,
)
private val BugMonoBodyBaseStyle = TextStyle(
    fontSize = 12.sp,
    lineHeight = 17.sp,
    fontWeight = FontWeight.Normal,
    fontFamily = FontFamily.Monospace,
)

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
    // Pre-filtered strictly off Dispatchers.Main inside MainViewModel (zero in-composable filter/alloc).
    val visibleBugs = state.visibleBugs.items
    var expandedId by remember(state.selectedUpid, state.traceHandle) {
        mutableStateOf<String?>(null)
    }
    val onToggleExpandById: (String) -> Unit = remember(state.selectedUpid, state.traceHandle) {
        { id -> expandedId = if (expandedId == id) null else id }
    }

    val scoreColor = when {
        report.healthScore >= 85 -> PtSemanticColors.Healthy
        report.healthScore >= 60 -> PtSemanticColors.Medium
        else -> PtSemanticColors.Critical
    }
    val cardBg = MaterialTheme.colorScheme.surfaceContainerLow
    val containerBg = MaterialTheme.colorScheme.surfaceContainer
    val secondaryBg = MaterialTheme.colorScheme.secondaryContainer
    val outlineColor = MaterialTheme.colorScheme.outlineVariant
    val primaryColor = MaterialTheme.colorScheme.primary
    val onSurfaceColor = MaterialTheme.colorScheme.onSurface
    val onSurfaceVariantColor = MaterialTheme.colorScheme.onSurfaceVariant
    val onSecondaryContainerColor = MaterialTheme.colorScheme.onSecondaryContainer
    val jumpLabel = stringResource(R.string.action_jump_timeline)

    // Pre-baked TextStyles eliminate LocalContentColor / LocalTextStyle lookups inside hot LazyColumn rows.
    val criticalTitleStyle = remember { BugTitleBaseStyle.copy(color = PtSemanticColors.Critical) }
    val highTitleStyle = remember { BugTitleBaseStyle.copy(color = PtSemanticColors.High) }
    val mediumTitleStyle = remember { BugTitleBaseStyle.copy(color = PtSemanticColors.Medium) }
    val lowTitleStyle = remember { BugTitleBaseStyle.copy(color = PtSemanticColors.Low) }
    val subtitleStyle = remember(onSurfaceVariantColor) { BugBodyBaseStyle.copy(color = onSurfaceVariantColor) }
    val sectionLabelStyle = remember(onSurfaceVariantColor) { BugLabelBaseStyle.copy(color = onSurfaceVariantColor) }
    val monoBodyStyle = remember(onSurfaceColor) { BugMonoBodyBaseStyle.copy(color = onSurfaceColor) }
    val fixBodyStyle = remember(primaryColor) { BugBodyBaseStyle.copy(color = primaryColor) }
    val impTitleStyle = remember(onSecondaryContainerColor) { BugTitleBaseStyle.copy(color = onSecondaryContainerColor) }

    LazyColumn(
        modifier = modifier
            .fillMaxSize()
            .padding(horizontal = 4.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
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
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(containerBg, FlatCardShape)
                    .border(1.dp, outlineColor, FlatCardShape)
                    .padding(16.dp)
                    .testTag("health_score_card"),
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
                        color = onSurfaceVariantColor,
                    )
                }
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(
                        text = "${report.healthScore}",
                        style = MaterialTheme.typography.headlineMedium,
                        fontWeight = FontWeight.Bold,
                        color = scoreColor,
                    )
                    BasicText("/100", style = subtitleStyle)
                    IconButton(
                        onClick = onRescan,
                        modifier = Modifier.testTag("rescan_bugs_button"),
                    ) {
                        Icon(Icons.Filled.Refresh, contentDescription = "Rescan bugs")
                    }
                }
            }
        }

        item(key = "plain_text_export_actions", contentType = "export_actions") {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(containerBg, FlatCardShape)
                    .border(1.dp, outlineColor, FlatCardShape)
                    .padding(14.dp)
                    .testTag("bug_export_actions_card"),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                BasicText(
                    text = if (selectedProc != null) {
                        "AI-Deep Single-App Report (${selectedProc.primaryLabel})"
                    } else {
                        "AI-Deep Plain-Text Bug Reports"
                    },
                    style = fixBodyStyle.copy(fontSize = 13.sp, lineHeight = 18.sp, fontWeight = FontWeight.SemiBold),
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

        if (report.improvements.isNotEmpty()) {
            item(key = "top_improvements", contentType = "improvements") {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(secondaryBg, FlatCardShape)
                        .padding(16.dp)
                        .testTag("top_improvements_card"),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        text = "Top App Improvements",
                        style = MaterialTheme.typography.titleMedium,
                        color = onSecondaryContainerColor,
                    )
                    report.improvements.take(5).forEach { imp ->
                        BasicText(
                            text = imp.formattedHeader.ifEmpty {
                                "#${imp.rank} ${imp.title} (${imp.findingCount}×)"
                            },
                            style = impTitleStyle,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                        BasicText(
                            text = imp.action,
                            style = subtitleStyle,
                            maxLines = 3,
                            overflow = TextOverflow.Ellipsis,
                        )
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

        if (visibleBugs.isEmpty()) {
            item(key = "empty_findings", contentType = "empty") {
                BasicText(
                    text = if (state.summary == null) {
                        "Open a .perfetto-trace file to scan automatically for ANRs, jank, slow Binder IPC, memory limits, crashes, and startup bottlenecks."
                    } else {
                        "No findings match the current filter."
                    },
                    style = subtitleStyle,
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 12.dp, vertical = 4.dp)
                        .background(cardBg, FlatCardShape)
                        .padding(20.dp),
                )
            }
        } else {
            items(
                items = visibleBugs,
                key = { it.id },
                contentType = { "bug_row" },
            ) { bug ->
                val titleStyle = when (bug.severity) {
                    "Critical" -> criticalTitleStyle
                    "High" -> highTitleStyle
                    "Medium" -> mediumTitleStyle
                    else -> lowTitleStyle
                }
                BugRow(
                    bug = bug,
                    expanded = expandedId == bug.id,
                    cardBg = cardBg,
                    outlineColor = outlineColor,
                    titleStyle = titleStyle,
                    subtitleStyle = subtitleStyle,
                    sectionLabelStyle = sectionLabelStyle,
                    monoBodyStyle = monoBodyStyle,
                    fixBodyStyle = fixBodyStyle,
                    jumpLabel = jumpLabel,
                    onToggleExpand = onToggleExpandById,
                    onJump = onJumpToBug,
                    onCopy = onCopyBug,
                    onAiFix = onAiDeepFix,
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
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(MaterialTheme.colorScheme.surfaceContainer, FlatCardShape)
            .border(1.dp, MaterialTheme.colorScheme.outlineVariant, FlatCardShape)
            .padding(start = 12.dp, end = 8.dp, top = 6.dp, bottom = 6.dp)
            .testTag("bugs_scanning_app_banner"),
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

/**
 * Single-pass flat bug row: collapsed state emits STRICTLY 2 [BasicText] nodes inside a flat
 * [Column] (no Card, no ripple, no badges/chips/icons, zero CompositionLocal lookups).
 * Expanded evidence, call chain, and action buttons compose strictly when `expandedId == bug.id`.
 */
@Composable
private fun BugRow(
    bug: BugFindingUi,
    expanded: Boolean,
    cardBg: Color,
    outlineColor: Color,
    titleStyle: TextStyle,
    subtitleStyle: TextStyle,
    sectionLabelStyle: TextStyle,
    monoBodyStyle: TextStyle,
    fixBodyStyle: TextStyle,
    jumpLabel: String,
    onToggleExpand: (String) -> Unit,
    onJump: (BugFindingUi) -> Unit,
    onCopy: (BugFindingUi) -> Unit,
    onAiFix: (BugFindingUi) -> Unit,
) {
    val headerText = remember(bug.id, bug.severity, bug.title) {
        "[${bug.severity}] ${bug.title}"
    }
    val subtitleText = remember(bug.shortSubtitle, bug.threadName, bug.tid, bug.rootCause) {
        bug.shortSubtitle.ifEmpty {
            "Thread: ${bug.threadName} (tid=${bug.tid}) — ${bug.rootCause}"
        }
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 12.dp, vertical = 3.dp)
            .background(cardBg, FlatCardShape)
            .clickable(
                interactionSource = null,
                indication = null,
                onClick = { onToggleExpand(bug.id) },
            )
            .heightIn(min = 48.dp)
            .padding(horizontal = 12.dp, vertical = 10.dp)
            .testTag("bug_card_${bug.id}"),
        verticalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        BasicText(
            text = headerText,
            style = titleStyle,
            maxLines = if (expanded) 4 else 1,
            overflow = TextOverflow.Ellipsis,
            softWrap = expanded,
        )
        BasicText(
            text = subtitleText,
            style = subtitleStyle,
            maxLines = if (expanded) 10 else 1,
            overflow = TextOverflow.Ellipsis,
            softWrap = expanded,
        )

        if (expanded) {
            HorizontalDivider(
                color = outlineColor,
                modifier = Modifier.padding(vertical = 6.dp),
            )
            if (bug.evidenceSummary.isNotBlank()) {
                BasicText(
                    text = "Call Chain / Evidence",
                    style = sectionLabelStyle,
                )
                BasicText(
                    text = bug.evidenceSummary,
                    style = monoBodyStyle,
                    softWrap = true,
                )
            }
            BasicText(
                text = "Thread State / Context",
                style = sectionLabelStyle,
                modifier = Modifier.padding(top = 4.dp),
            )
            val contextText = remember(bug.expandedContextLabel, bug.threadName, bug.tid, bug.formattedTime) {
                bug.expandedContextLabel.ifEmpty {
                    "${bug.threadName} (tid=${bug.tid}) · ${bug.formattedTime}"
                }
            }
            BasicText(
                text = contextText,
                style = monoBodyStyle,
                softWrap = true,
            )
            BasicText(
                text = "Fix Action",
                style = sectionLabelStyle,
                modifier = Modifier.padding(top = 4.dp),
            )
            BasicText(
                text = bug.improvementAction,
                style = fixBodyStyle,
                softWrap = true,
            )
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 8.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                FilledTonalButton(
                    onClick = { onJump(bug) },
                    shape = FlatCardShape,
                    modifier = Modifier.weight(1f).heightIn(min = 48.dp),
                ) {
                    Text(jumpLabel, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
                OutlinedButton(
                    onClick = { onCopy(bug) },
                    shape = FlatCardShape,
                    modifier = Modifier.heightIn(min = 48.dp),
                ) {
                    Text("Copy", maxLines = 1)
                }
                OutlinedButton(
                    onClick = { onAiFix(bug) },
                    shape = FlatCardShape,
                    modifier = Modifier.heightIn(min = 48.dp),
                ) {
                    Text("AI Fix", maxLines = 1)
                }
            }
        }
    }
}
