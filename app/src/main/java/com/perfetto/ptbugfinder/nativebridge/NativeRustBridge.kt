package com.perfetto.ptbugfinder.nativebridge

import androidx.annotation.Keep
import java.nio.ByteBuffer

/**
 * Panic-safe JNI bridge for `libptbugfinder_rust.so`.
 *
 * Every `@JvmStatic external` method matches its exact symbol in `src/jni_bridge.rs`
 * and is protected against R8 shrinking, obfuscation, and AGP 9.1+ repackaging
 * by `@Keep` and `app/proguard-rules.pro`.
 */
@Keep
object NativeRustBridge {

    val isLoaded: Boolean = try {
        System.loadLibrary("ptbugfinder_rust")
        true
    } catch (_: UnsatisfiedLinkError) {
        false
    }

    @JvmStatic
    external fun nativeInit(cacheDir: String)

    @Keep
    @JvmStatic
    external fun nativeOnTrimMemory(level: Int)

    @JvmStatic
    external fun nativeOpenTraceFd(fd: Int, displayName: String): Long

    @JvmStatic
    external fun nativeOpenTracePath(path: String, displayName: String): Long

    @JvmStatic
    external fun nativeGetLoadProgress(handle: Long): String

    @JvmStatic
    external fun nativeCloseTrace(handle: Long)

    @JvmStatic
    external fun nativeGetTraceOverview(handle: Long): String

    @JvmStatic
    external fun nativeRunBugScan(handle: Long, targetUpid: Long, startNs: Long, endNs: Long): String

    @JvmStatic
    external fun nativeExecuteSql(handle: Long, sql: String, maxRows: Int): String

    @JvmStatic
    external fun nativeRunPivot(handle: Long, configJson: String): String

    @JvmStatic
    external fun nativeBuildFlamegraph(handle: Long, configJson: String): String

    @JvmStatic
    external fun nativeGetSliceDetails(handle: Long, sliceId: Long): String

    @JvmStatic
    external fun nativeGetAreaSelectionSummary(
        handle: Long,
        startNs: Long,
        endNs: Long,
        trackIds: LongArray,
    ): String

    @JvmStatic
    external fun nativeSearchTrace(handle: Long, query: String, limit: Int): String

    @JvmStatic
    external fun nativePopulateViewportBuffer(
        handle: Long,
        viewportJson: String,
        outBuffer: ByteBuffer,
    ): Int

    @JvmStatic
    external fun nativeFetchProviderModels(providerJson: String): String

    @JvmStatic
    external fun nativeStartAiAnalysis(
        handle: Long,
        requestJson: String,
        callback: AiStreamCallback,
    ): Long

    @JvmStatic
    external fun nativeCancelAiAnalysis(jobId: Long)

    @Keep
    @JvmStatic
    external fun nativeGenerateCopyPayload(handle: Long, optionsJson: String): String

    @Keep
    @JvmStatic
    external fun nativeExportToFd(handle: Long, optionsJson: String, outFd: Int): String

    @Keep
    @JvmStatic
    external fun nativeExportToPath(handle: Long, optionsJson: String, destPath: String): String
}
