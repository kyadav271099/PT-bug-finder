package com.perfetto.ptbugfinder.nativebridge

import androidx.annotation.Keep

/**
 * Callback interface invoked from native Rust (`libptbugfinder_rust.so`)
 * during HTTP/2 SSE streaming responses from configured AI providers.
 *
 * Kept verbatim (exact FQCN + method descriptors) by `@Keep` and `app/proguard-rules.pro`.
 */
@Keep
interface AiStreamCallback {
    fun onChunk(delta: String)
    fun onComplete(fullResponse: String)
    fun onError(code: String, message: String)
}
