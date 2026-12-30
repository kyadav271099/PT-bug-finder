package com.perfetto.ptbugfinder

import android.app.Application
import android.content.ComponentCallbacks2
import com.perfetto.ptbugfinder.nativebridge.NativeRendererBridge
import com.perfetto.ptbugfinder.nativebridge.NativeRustBridge

/**
 * Loads native libraries in strict dependency order (`c++_shared` -> `ptbugfinder_rust` ->
 * `ptbugfinder_cpp`), initializes Rust with `cacheDir`, and forwards Android memory-trim
 * signals natively.
 *
 * Intentionally does NOT read `resources.displayMetrics` here: Android 17 flags display/UI
 * queries on an `Application` instance as a non-UI Context violation (`UiContextUtils`).
 * `NativeRendererBridge.nativeInit(cacheDir, density)` is invoked from `MainActivity` with a
 * real Activity UI Context.
 */
class PTBugFinderApp : Application() {

    override fun onCreate() {
        super.onCreate()
        loadNativeLibrariesInOrder()
        if (NativeRustBridge.isLoaded) {
            NativeRustBridge.nativeInit(cacheDir.absolutePath)
        }
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        // Android 14+ deprecated TRIM_MEMORY_RUNNING_*; forward UI_HIDDEN / BACKGROUND / higher trims natively.
        if (level >= ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN) {
            if (NativeRustBridge.isLoaded) {
                NativeRustBridge.nativeOnTrimMemory(level)
            }
            if (NativeRendererBridge.isLoaded) {
                NativeRendererBridge.nativeOnTrimMemory(level)
            }
        }
    }

    companion object {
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
