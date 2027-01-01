package com.perfetto.ptbugfinder

import android.app.Application
import android.content.ComponentCallbacks2
import android.util.Log
import com.perfetto.ptbugfinder.nativebridge.NativeRendererBridge
import com.perfetto.ptbugfinder.nativebridge.NativeRustBridge
import com.perfetto.ptbugfinder.storage.SecureKeyStore
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch

/**
 * Loads native libraries in strict dependency order (`c++_shared` -> `ptbugfinder_rust` ->
 * `ptbugfinder_cpp`), initializes Rust with `cacheDir` and preloads [SecureKeyStore] completely
 * off the main thread on a shared bounded IO pool, and forwards Android memory-trim signals
 * asynchronously.
 *
 * Intentionally does NOT access `WindowManager`, `Display`, `Configuration`, `WindowMetrics`,
 * `displayMetrics`, or any UI/Adaptive helper: Android 17 flags those calls on an `Application`
 * instance as non-UI Context violations (`UiContextUtils`). All UI/display initialization lives
 * strictly inside `MainActivity`.
 */
class PTBugFinderApp : Application() {

    override fun onCreate() {
        super.onCreate()
        loadNativeLibrariesInOrder()
        val appContext = applicationContext
        val vault = getSecureKeyStore(appContext)
        // Resolve cacheDir, preload SecureKeyStore, and initialize SQLite/Rust tmp dir strictly
        // off Dispatchers.Main to eliminate cold-start main-thread D-state VFS stalls
        // (PTB-0155, PTB-0075, PTB-0044, PTB-0065).
        appScope.launch {
            val cachePath = try {
                appContext.cacheDir.absolutePath
            } catch (t: Throwable) {
                Log.e(TAG, "Failed resolving cacheDir off main thread", t)
                ""
            }
            if (!cacheDirPathReady.isCompleted) {
                cacheDirPathReady.complete(cachePath)
            }
            val rustOk = if (NativeRustBridge.isLoaded && cachePath.isNotEmpty()) {
                try {
                    NativeRustBridge.nativeInit(cachePath)
                    true
                } catch (t: Throwable) {
                    Log.e(TAG, "Background NativeRustBridge.nativeInit failed", t)
                    false
                }
            } else {
                false
            }
            if (!rustInitReady.isCompleted) {
                rustInitReady.complete(rustOk)
            }
            try {
                vault.preload()
            } catch (t: Throwable) {
                Log.w(TAG, "Background SecureKeyStore preload failed", t)
            } finally {
                if (!keyStoreReady.isCompleted) {
                    keyStoreReady.complete(true)
                }
            }
        }
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        // Android 14+ deprecated TRIM_MEMORY_RUNNING_*; forward UI_HIDDEN / BACKGROUND / higher trims
        // on the shared bounded IO dispatcher so the main thread returns in < 0.1 ms with zero extra threads.
        if (level >= ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN) {
            appScope.launch {
                try {
                    if (NativeRustBridge.isLoaded && rustInitReady.isCompleted && rustInitReady.await()) {
                        NativeRustBridge.nativeOnTrimMemory(level)
                    }
                    if (NativeRendererBridge.isLoaded) {
                        NativeRendererBridge.nativeOnTrimMemory(level)
                    }
                } catch (t: Throwable) {
                    Log.w(TAG, "Background onTrimMemory($level) failed", t)
                }
            }
        }
    }

    companion object {
        private const val TAG = "PTBugFinderApp"

        /** Shared bounded IO pool (max 2 workers) to keep active process thread count < 30. */
        val boundedIoDispatcher: CoroutineDispatcher = Dispatchers.IO.limitedParallelism(2)

        /** Shared bounded CPU/compute pool (max 2 workers) for JSON parsing, filtering, and viewport pumps. */
        val boundedComputeDispatcher: CoroutineDispatcher = Dispatchers.Default.limitedParallelism(2)

        /** Process-scoped coroutine scope backed strictly by [boundedIoDispatcher]. */
        val appScope: CoroutineScope = CoroutineScope(SupervisorJob() + boundedIoDispatcher)

        /** Completed off the main thread once `cacheDir.absolutePath` is resolved. */
        val cacheDirPathReady: CompletableDeferred<String> = CompletableDeferred()

        /** Completed off the main thread once `NativeRustBridge.nativeInit` has returned. */
        val rustInitReady: CompletableDeferred<Boolean> = CompletableDeferred()

        /** Completed off the main thread once [SecureKeyStore] settings & keys are cached in memory. */
        val keyStoreReady: CompletableDeferred<Boolean> = CompletableDeferred()

        @Volatile
        private var sharedKeyStore: SecureKeyStore? = null

        fun getSecureKeyStore(context: android.content.Context): SecureKeyStore {
            sharedKeyStore?.let { return it }
            return synchronized(this) {
                sharedKeyStore ?: SecureKeyStore(context.applicationContext).also {
                    sharedKeyStore = it
                }
            }
        }

        @Volatile
        var cppSharedLoaded: Boolean = false
            private set

        private fun loadNativeLibrariesInOrder() {
            cppSharedLoaded = try {
                System.loadLibrary("c++_shared")
                true
            } catch (_: UnsatisfiedLinkError) {
                false
            }
            // Touch lazy singletons in strict dependency order.
            NativeRustBridge.isLoaded
            NativeRendererBridge.isLoaded
        }
    }
}
