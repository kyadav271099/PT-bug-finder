package com.perfetto.ptbugfinder.nativebridge

import android.view.Surface
import androidx.annotation.Keep
import java.nio.ByteBuffer

/**
 * JNI bridge for the C++20 pure Vulkan timeline & flamegraph renderer (`libptbugfinder_cpp.so`).
 *
 * Negotiates Vulkan 1.4 -> 1.3 -> 1.1 dynamically via `dlopen("libvulkan.so")` with zero
 * OpenGL ES or EGL dependencies. Protected from R8 repackaging by `@Keep` and `proguard-rules.pro`.
 *
 * Every method matches its exact singleton symbol in `app/src/main/cpp/jni_renderer_bridge.cpp`.
 */
@Keep
object NativeRendererBridge {

    const val VIEW_MODE_TIMELINE = 0
    const val VIEW_MODE_FLAMEGRAPH = 1

    const val AREA_SELECT_START = 0
    const val AREA_SELECT_UPDATE = 1
    const val AREA_SELECT_FINISH = 2
    const val AREA_SELECT_CLEAR = 3

    val isLoaded: Boolean = try {
        System.loadLibrary("ptbugfinder_cpp")
        true
    } catch (_: UnsatisfiedLinkError) {
        false
    }

    external fun nativeProbeVulkanVersion(): Int

    external fun nativeQueryRuntimePageSize(): Long

    external fun nativeEmbeddedShaderWordCount(): Long

    external fun nativeInit(cacheDir: String, density: Float)

    external fun nativeSurfaceCreated(surface: Surface, width: Int, height: Int)

    external fun nativeSurfaceChanged(width: Int, height: Int, density: Float)

    external fun nativeSurfaceDestroyed()

    external fun nativeDetachSurface()

    external fun nativeUploadViewportBuffer(directBuffer: ByteBuffer, byteLength: Int): Boolean

    external fun nativeSetViewMode(mode: Int)

    /**
     * Pauses/resumes `AChoreographer` vsync rendering cleanly on the single permanent `SurfaceView`
     * without destroying the Vulkan swapchain. Matches C++20 `nativeSetRenderPaused(jboolean)` 1:1.
     */
    @Keep
    external fun nativeSetRenderPaused(paused: Boolean)

    /**
     * Locks/unlocks touch pan, pinch-zoom, fling inertia, and area selection while typing in
     * the Timeline search bar, browsing a modal sheet, or viewing non-canvas tabs.
     */
    external fun nativeSetInputLocked(locked: Boolean)

    external fun nativeOnScroll(dxPx: Float, dyPx: Float)

    external fun nativeOnPan(dxPx: Float, dyPx: Float)

    external fun nativeOnPinchZoom(focalXPx: Float, scaleFactor: Float)

    external fun nativeOnFling(velocityX: Float, velocityY: Float)

    external fun nativeAreaSelect(phase: Int, xPx: Float, yPx: Float)

    /** Returns `[itemType, itemId, trackId, tsNs]`, or null on error. */
    external fun nativeHitTest(xPx: Float, yPx: Float): LongArray?

    external fun nativeFocusRange(tsStartNs: Long, tsEndNs: Long, trackId: Long)

    /** Zooms horizontally around viewport center (`1.6f` = Zoom In, `0.625f` = Zoom Out). */
    external fun nativeZoomByFactor(factor: Float)

    /** Resets viewport to full trace `[traceMinNs, traceMaxNs]` and `scrollY = 0`. */
    external fun nativeResetViewport()

    /** Centers timeline on a bug (`>= 25 ms` minimum span) and scrolls `trackId` into view. */
    external fun nativeFocusBug(tsNs: Long, durNs: Long, trackId: Long)

    /** Toggles the on-canvas sticky left track-label gutter without shifting horizontal zoom. */
    external fun nativeSetTrackGutterVisible(visible: Boolean)

    /** Returns `[viewStartNs, viewEndNs]`. */
    external fun nativeGetViewRange(): LongArray?

    /**
     * Fills `outBounds` (length >= 6) with
     * `[viewStartNs, viewEndNs, floatBits(scrollY), areaStartNs, areaEndNs, needsRefreshFlag]`.
     */
    external fun nativeGetViewportWindow(outBounds: LongArray)

    /** Returns true only when pan/zoom/scroll leaves the cached 2.5x overscan window. */
    external fun nativeNeedsViewportRefresh(): Boolean

    /**
     * Returns `[fps, cpuMs, gpuMs, thermalHeadroom, targetHz, drawCalls, visibleRects,
     * coalescedSlices, vkMajor, vkMinor, hostImageCopy, thermallyThrottled]`.
     */
    external fun nativeGetPerfStats(): FloatArray?

    external fun nativeOnTrimMemory(level: Int)

    external fun nativeDestroy()
}
