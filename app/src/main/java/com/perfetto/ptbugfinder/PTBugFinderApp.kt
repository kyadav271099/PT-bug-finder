package com.perfetto.ptbugfinder

import android.app.Application
import android.content.ComponentCallbacks2
import android.util.Log
import com.perfetto.ptbugfinder.nativebridge.NativeRendererBridge
import com.perfetto.ptbugfinder.nativebridge.NativeRustBridge
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors

/**
 * Loads native libraries in strict dependency order (`c++_shared` -> `ptbugfinder_rust` ->
 * `ptbugfinder_cpp`), initializes Rust with `cacheDir`, and forwards Android memory-trim
 * signals natively off the main thread.
 *
 * Intentionally does NOT access `WindowManager`, `Display`, `Configuration`, `WindowMetrics`,
 * `displayMetrics`, or any UI/Adaptive helper: Android 17 flags those calls on an `Application`
 * instance as non-UI Context violations (`UiContextUtils`). All UI/display initialization lives
 * strictly inside `MainActivity`.
 */
class PTBugFinderApp : Application() {

    private val trimExecutor: ExecutorService = Executors.newSingleThreadExecutor { runnable ->
        Thread(runnable, "ptbf-trim").apply {
            isDaemon = true
            priority = Thread.MIN_PRIORITY
        }
    }

    override fun onCreate() {
        super.onCreate()
        loadNativeLibrariesInOrder()
        if (NativeRustBridge.isLoaded) {
            NativeRustBridge.nativeInit(cacheDir.absolutePath)
        }
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        // Android 14+ deprecated TRIM_MEMORY_RUNNING_*; forward UI_HIDDEN / BACKGROUND / higher trims
        // asynchronously so the main thread returns in < 0.1 ms with zero frame drops.
        if (level >= ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN) {
            trimExecutor.execute {
                try {
                    if (NativeRustBridge.isLoaded) {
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
