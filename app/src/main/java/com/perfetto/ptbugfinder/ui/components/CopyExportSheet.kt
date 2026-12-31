package com.perfetto.ptbugfinder.ui.components

import android.content.Context
import android.util.Log
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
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
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Share
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.perfetto.ptbugfinder.R
import com.perfetto.ptbugfinder.ui.ExportFormatSpec
import com.perfetto.ptbugfinder.ui.theme.PtSemanticColors

/**
 * Flat in-window Copy & Export overlay panel.
 *
 * Uses a single-window `Box` + dark scrim (`0xB3000000`) instead of `ModalBottomSheet` so no new
 * Android Window / `BLASTBufferQueue` is allocated and Adreno HWUI avoids shader compilation stalls.
 */
@Composable
fun CopyExportBottomSheet(
    selectedAppLabel: String? = null,
    hasSelectedApp: Boolean = false,
    traceHandle: Long = -1L,
    selectedUpid: Long? = null,
    isExporting: Boolean = false,
    onDismiss: () -> Unit,
    onCopy: (ExportFormatSpec) -> Unit,
    onSaveToDevice: (ExportFormatSpec) -> Unit,
    onShare: (Context, ExportFormatSpec) -> Unit,
) {
    val context = LocalContext.current
    val consumeClick = remember { MutableInteractionSource() }
    val scrimClick = remember { MutableInteractionSource() }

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
            .testTag("copy_export_sheet"),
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
                .heightIn(max = 680.dp)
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
                    .padding(horizontal = 20.dp)
                    .padding(top = 12.dp, bottom = 18.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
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
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = stringResource(R.string.export_sheet_title),
                            style = MaterialTheme.typography.titleLarge,
                        )
                        Text(
                            text = stringResource(R.string.export_sheet_subtitle),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 2,
                        )
                    }
                    IconButton(
                        onClick = onDismiss,
                        modifier = Modifier.testTag("close_export_sheet_button"),
                    ) {
                        Icon(
                            imageVector = Icons.Filled.Close,
                            contentDescription = stringResource(R.string.action_close),
                        )
                    }
                }

                // Prominent AI-Deep Strict Single-App Text Export card.
                Card(
                    colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerHigh),
                    elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
                    border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Column(
                        modifier = Modifier.padding(14.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(
                            text = if (hasSelectedApp && !selectedAppLabel.isNullOrBlank()) {
                                "AI-Deep Strict Single-App Export"
                            } else {
                                "Plain-Text Bug Export"
                            },
                            style = MaterialTheme.typography.titleSmall,
                            color = MaterialTheme.colorScheme.primary,
                        )
                        if (hasSelectedApp && !selectedAppLabel.isNullOrBlank()) {
                            Text(
                                text = "Isolated to: $selectedAppLabel (zero other apps)",
                                style = MaterialTheme.typography.labelSmall,
                                fontFamily = FontFamily.Monospace,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        Button(
                            onClick = {
                                Log.i(
                                    "PTBugFinderUI",
                                    "Copy App Bugs clicked: handle=$traceHandle targetUpid=${selectedUpid ?: -1L}",
                                )
                                onCopy(ExportFormatSpec.SELECTED_APP_BUGS_TXT)
                                onDismiss()
                            },
                            modifier = Modifier
                                .fillMaxWidth()
                                .heightIn(min = 48.dp)
                                .testTag("sheet_copy_selected_app_txt_button"),
                        ) {
                            Text(
                                text = if (isExporting) "Exporting…" else "Copy App Bugs (AI Detailed .txt)",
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
                                        "Save App Bugs clicked: handle=$traceHandle targetUpid=${selectedUpid ?: -1L}",
                                    )
                                    onSaveToDevice(ExportFormatSpec.SELECTED_APP_BUGS_TXT)
                                    onDismiss()
                                },
                                modifier = Modifier
                                    .weight(1f)
                                    .heightIn(min = 48.dp)
                                    .testTag("sheet_export_selected_app_txt_button"),
                            ) {
                                Text("Save App (.txt)", maxLines = 1, overflow = TextOverflow.Ellipsis)
                            }
                            OutlinedButton(
                                onClick = {
                                    val spec = if (hasSelectedApp) {
                                        ExportFormatSpec.SELECTED_APP_BUGS_TXT
                                    } else {
                                        ExportFormatSpec.ALL_APPS_BUGS_TXT
                                    }
                                    Log.i(
                                        "PTBugFinderUI",
                                        "Share Bugs clicked: handle=$traceHandle format=${spec.wireName} targetUpid=${selectedUpid ?: -1L}",
                                    )
                                    onShare(context, spec)
                                    onDismiss()
                                },
                                modifier = Modifier
                                    .weight(1f)
                                    .heightIn(min = 48.dp)
                                    .testTag("sheet_share_bugs_txt_button"),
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
                                    "Export All Apps clicked: handle=$traceHandle",
                                )
                                onSaveToDevice(ExportFormatSpec.ALL_APPS_BUGS_TXT)
                                onDismiss()
                            },
                            modifier = Modifier
                                .fillMaxWidth()
                                .heightIn(min = 48.dp)
                                .testTag("sheet_export_all_apps_txt_button"),
                        ) {
                            Text(
                                text = "Export All Apps (.txt)",
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }

                HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)

                LazyColumn(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f, fill = false),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    items(
                        items = ExportFormatSpec.entries,
                        key = { it.wireName },
                        contentType = { "export_format_card" },
                    ) { spec ->
                        ExportFormatCard(
                            spec = spec,
                            onCopy = {
                                onCopy(spec)
                                onDismiss()
                            },
                            onSave = {
                                onSaveToDevice(spec)
                                onDismiss()
                            },
                            onShare = {
                                onShare(context, spec)
                                onDismiss()
                            },
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun ExportFormatCard(
    spec: ExportFormatSpec,
    onCopy: () -> Unit,
    onSave: () -> Unit,
    onShare: () -> Unit,
) {
    Card(
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLow),
        elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier.padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(spec.label, style = MaterialTheme.typography.titleSmall)
            Text(
                spec.description,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                FilledTonalButton(
                    onClick = onCopy,
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 48.dp)
                        .testTag("copy_${spec.wireName}_button"),
                ) {
                    Text(stringResource(R.string.action_copy_clipboard), maxLines = 1)
                }
                OutlinedButton(
                    onClick = onSave,
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 48.dp)
                        .testTag("save_${spec.wireName}_button"),
                ) {
                    Text("Save", maxLines = 1)
                }
                OutlinedButton(
                    onClick = onShare,
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 48.dp)
                        .testTag("share_${spec.wireName}_button"),
                ) {
                    Text(stringResource(R.string.action_share), maxLines = 1)
                }
            }
        }
    }
}
