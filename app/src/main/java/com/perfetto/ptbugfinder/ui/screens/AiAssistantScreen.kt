package com.perfetto.ptbugfinder.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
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
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import com.perfetto.ptbugfinder.R
import com.perfetto.ptbugfinder.ui.BUILTIN_AI_PROVIDERS
import com.perfetto.ptbugfinder.ui.ExportFormatSpec
import com.perfetto.ptbugfinder.ui.MainUiState
import com.perfetto.ptbugfinder.ui.TokenBudgetOption
import com.perfetto.ptbugfinder.ui.theme.PtSemanticColors

private val FlatCardShape = RoundedCornerShape(8.dp)

@Composable
fun AiAssistantScreen(
    state: MainUiState,
    onSelectProvider: (String) -> Unit,
    onUpdateConfig: (baseUrl: String, apiKey: String, modelId: String) -> Unit,
    onDiscoverModels: () -> Unit,
    onModelSearchChange: (String) -> Unit,
    onSelectBudget: (TokenBudgetOption) -> Unit,
    onQuestionChange: (String) -> Unit,
    onRunFullAudit: () -> Unit,
    onRunSecondOpinion: () -> Unit,
    onCancel: () -> Unit,
    onCopyResponse: () -> Unit,
    onExportReport: (ExportFormatSpec) -> Unit,
    onRequestLocalNetworkPermission: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val activePreset = BUILTIN_AI_PROVIDERS.firstOrNull { it.id == state.selectedProviderId }
    val matchingModels = (state.discoveredModels.map { it.id } + (activePreset?.sampleModels ?: emptyList()))
        .distinct()
        .filter { state.modelSearchFilter.isBlank() || it.contains(state.modelSearchFilter, ignoreCase = true) }

    LazyColumn(
        modifier = modifier
            .fillMaxSize()
            .padding(horizontal = 16.dp, vertical = 10.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        if (state.needsLocalNetworkPermission) {
            item {
                Card(
                    shape = FlatCardShape,
                    elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
                    colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.errorContainer),
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Column(
                        modifier = Modifier.padding(14.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(
                            text = stringResource(R.string.local_net_rationale),
                            color = MaterialTheme.colorScheme.onErrorContainer,
                            style = MaterialTheme.typography.bodySmall,
                        )
                        Button(
                            onClick = onRequestLocalNetworkPermission,
                            modifier = Modifier.testTag("grant_local_network_button"),
                        ) {
                            Text(stringResource(R.string.action_grant_local_net))
                        }
                    }
                }
            }
        }

        item {
            Row(
                modifier = Modifier.horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                BUILTIN_AI_PROVIDERS.forEach { p ->
                    FilterChip(
                        selected = state.selectedProviderId == p.id,
                        onClick = { onSelectProvider(p.id) },
                        label = { Text(p.displayName) },
                        modifier = Modifier.testTag("provider_chip_${p.id}"),
                    )
                }
            }
        }

        item {
            Card(
                shape = FlatCardShape,
                elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
                colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLow),
            ) {
                Column(
                    modifier = Modifier.fillMaxWidth().padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    OutlinedTextField(
                        value = state.providerBaseUrl,
                        onValueChange = { onUpdateConfig(it, state.providerApiKey, state.providerModelId) },
                        label = { Text("Endpoint Base URL") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                    )
                    OutlinedTextField(
                        value = state.providerApiKey,
                        onValueChange = { onUpdateConfig(state.providerBaseUrl, it, state.providerModelId) },
                        label = { Text(if (activePreset?.isLocal == true) "API Key (optional for local)" else "API Key (Keystore AES-GCM)") },
                        visualTransformation = PasswordVisualTransformation(),
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth().testTag("ai_api_key_input"),
                    )
                    OutlinedTextField(
                        value = state.providerModelId,
                        onValueChange = { onUpdateConfig(state.providerBaseUrl, state.providerApiKey, it) },
                        label = { Text("Model ID (editable / custom)") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth().testTag("ai_model_input"),
                    )
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        OutlinedTextField(
                            value = state.modelSearchFilter,
                            onValueChange = onModelSearchChange,
                            label = { Text("Filter models") },
                            singleLine = true,
                            modifier = Modifier.weight(1f),
                        )
                        FilledTonalButton(
                            onClick = onDiscoverModels,
                            enabled = !state.isFetchingModels,
                            modifier = Modifier.padding(top = 8.dp).testTag("fetch_models_button"),
                        ) {
                            Text(if (state.isFetchingModels) "…" else "Load /models")
                        }
                    }
                    Row(
                        modifier = Modifier.horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        matchingModels.take(15).forEach { m ->
                            FilterChip(
                                selected = state.providerModelId == m,
                                onClick = { onUpdateConfig(state.providerBaseUrl, state.providerApiKey, m) },
                                label = { Text(m, maxLines = 1) },
                            )
                        }
                    }
                }
            }
        }

        item {
            Row(
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                TokenBudgetOption.entries.forEach { b ->
                    FilterChip(
                        selected = state.tokenBudget == b,
                        onClick = { onSelectBudget(b) },
                        label = { Text(b.label) },
                        modifier = Modifier.testTag("budget_chip_${b.label}"),
                    )
                }
            }
        }

        item {
            OutlinedTextField(
                value = state.aiQuestion,
                onValueChange = onQuestionChange,
                label = { Text("Optional focus question (blank = full bug audit)") },
                minLines = 2,
                maxLines = 4,
                modifier = Modifier.fillMaxWidth().testTag("ai_question_input"),
            )
        }

        item {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (state.aiStreaming) {
                    Button(onClick = onCancel, modifier = Modifier.weight(1f).testTag("ai_cancel_button")) {
                        Text(stringResource(R.string.action_cancel))
                    }
                } else {
                    Button(onClick = onRunFullAudit, modifier = Modifier.weight(1f).testTag("ai_full_audit_button")) {
                        Text("Full Bug Audit")
                    }
                    FilledTonalButton(onClick = onRunSecondOpinion, modifier = Modifier.weight(1f).testTag("ai_second_opinion_button")) {
                        Text("2nd Opinion")
                    }
                }
            }
        }

        if (state.aiStreaming) {
            item(key = "ai_streaming_banner") {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(MaterialTheme.colorScheme.surfaceContainerHigh, FlatCardShape)
                        .padding(horizontal = 12.dp, vertical = 8.dp),
                ) {
                    Text(
                        text = "Streaming AI response…",
                        style = MaterialTheme.typography.labelMedium,
                        color = MaterialTheme.colorScheme.primary,
                    )
                }
            }
        }

        state.aiError?.let { err ->
            item {
                Text(err, color = PtSemanticColors.Critical, style = MaterialTheme.typography.bodySmall)
            }
        }

        if (state.aiResponseText.isNotEmpty()) {
            item {
                Card(
                    shape = FlatCardShape,
                    elevation = CardDefaults.cardElevation(defaultElevation = 0.dp),
                    colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainer),
                    modifier = Modifier.fillMaxWidth().testTag("ai_response_card"),
                ) {
                    Column(
                        modifier = Modifier.padding(14.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            OutlinedButton(onClick = onCopyResponse, modifier = Modifier.testTag("copy_ai_fix_button")) {
                                Text("Copy AI Fix")
                            }
                            OutlinedButton(onClick = { onExportReport(ExportFormatSpec.MARKDOWN) }) {
                                Text("Export AI Report")
                            }
                        }
                        SelectionContainer {
                            Text(
                                text = state.aiResponseText,
                                style = MaterialTheme.typography.bodyMedium,
                            )
                        }
                    }
                }
            }
        }
    }
}
