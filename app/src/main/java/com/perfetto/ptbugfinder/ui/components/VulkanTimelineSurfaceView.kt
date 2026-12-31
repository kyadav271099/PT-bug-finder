package com.perfetto.ptbugfinder.ui.components

import android.annotation.SuppressLint
import android.view.GestureDetector
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.viewinterop.AndroidView
import com.perfetto.ptbugfinder.nativebridge.NativeRendererBridge

/**
 * Pure Vulkan `SurfaceView` wrapper bound strictly to `NativeRendererBridge`.
 * Zero OpenGL ES / EGL surface calls; all gesture handling forwards straight to C++20 physics.
 *
 * Guards touch forwarding when [inputLocked] is true (e.g., while typing in the Timeline search
 * bar or browsing the modal Android App Picker) and ignores degenerate `<= 1px` surface resizes
 * so the timeline never shifts or zooms during transient window transitions.
 */
@SuppressLint("ClickableViewAccessibility")
@Composable
fun VulkanTimelineSurfaceView(
    modifier: Modifier = Modifier,
    rendererKey: Long = 1L,
    inputLocked: Boolean = false,
    onSurfaceReady: () -> Unit = {},
    onTapHitTest: (xPx: Float, yPx: Float) -> Unit = { _, _ -> },
    onViewportChanged: () -> Unit = {},
    onViewportSizeChanged: (widthPx: Float, heightPx: Float) -> Unit = { _, _ -> },
) {
    val currentInputLocked by rememberUpdatedState(inputLocked)
    val currentOnSurfaceReady by rememberUpdatedState(onSurfaceReady)
    val currentOnTapHitTest by rememberUpdatedState(onTapHitTest)
    val currentOnViewportChanged by rememberUpdatedState(onViewportChanged)
    val currentOnViewportSizeChanged by rememberUpdatedState(onViewportSizeChanged)

    key(rendererKey, NativeRendererBridge.isLoaded) {
        AndroidView(
            modifier = modifier.testTag("vulkan_timeline_surface"),
        factory = { context ->
            val uiDensity = context.resources.displayMetrics.density.coerceIn(1f, 6f)
            SurfaceView(context).apply {
                setWillNotDraw(true)
                setZOrderOnTop(false)

                val pollBounds = LongArray(6)
                var flingTicksRemaining = 0
                var stableTicks = 0
                var lastStartNs = Long.MIN_VALUE
                var lastEndNs = Long.MIN_VALUE
                var lastScrollBits = Long.MIN_VALUE
                var lastReportedW = -1
                var lastReportedH = -1
                var lastReportedDensity = -1f
                var surfaceAttached = false

                val flingPollRunnable = object : Runnable {
                    override fun run() {
                        if (!isAttachedToWindow || !NativeRendererBridge.isLoaded) {
                            flingTicksRemaining = 0
                            return
                        }
                        NativeRendererBridge.nativeGetViewportWindow(pollBounds)
                        val startNs = pollBounds[0]
                        val endNs = pollBounds[1]
                        val scrollBits = pollBounds[2]
                        val needsRefresh = pollBounds[5] != 0L
                        if (needsRefresh || NativeRendererBridge.nativeNeedsViewportRefresh()) {
                            currentOnViewportChanged()
                        }
                        if (startNs == lastStartNs && endNs == lastEndNs && scrollBits == lastScrollBits) {
                            stableTicks++
                        } else {
                            stableTicks = 0
                            lastStartNs = startNs
                            lastEndNs = endNs
                            lastScrollBits = scrollBits
                        }
                        flingTicksRemaining--
                        if (flingTicksRemaining > 0 && stableTicks < 3) {
                            postDelayed(this, 50L)
                        } else {
                            flingTicksRemaining = 0
                        }
                    }
                }

                fun cancelFlingPoll() {
                    flingTicksRemaining = 0
                    stableTicks = 0
                    removeCallbacks(flingPollRunnable)
                }

                fun startFlingPoll() {
                    cancelFlingPoll()
                    lastStartNs = Long.MIN_VALUE
                    lastEndNs = Long.MIN_VALUE
                    lastScrollBits = Long.MIN_VALUE
                    flingTicksRemaining = 40 // Up to 2s at 50ms cadence while momentum coasts.
                    postDelayed(flingPollRunnable, 50L)
                }

                val callback = object : SurfaceHolder.Callback {
                    override fun surfaceCreated(holder: SurfaceHolder) {
                        if (!NativeRendererBridge.isLoaded) return
                        val w = width.coerceAtLeast(1)
                        val h = height.coerceAtLeast(1)
                        if (w > 1 && h > 1) {
                            currentOnViewportSizeChanged(w.toFloat(), h.toFloat())
                            lastReportedW = w
                            lastReportedH = h
                            lastReportedDensity = resources.displayMetrics.density.coerceIn(1f, 6f)
                        }
                        if (!surfaceAttached && holder.surface != null && holder.surface.isValid) {
                            surfaceAttached = true
                            NativeRendererBridge.nativeSurfaceCreated(holder.surface, w, h)
                            currentOnSurfaceReady()
                        }
                    }

                    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                        if (!NativeRendererBridge.isLoaded) return
                        if (width <= 1 || height <= 1) return
                        val d = resources.displayMetrics.density.coerceIn(1f, 6f)
                        if (surfaceAttached && width == lastReportedW && height == lastReportedH && d == lastReportedDensity) {
                            return
                        }
                        lastReportedW = width
                        lastReportedH = height
                        lastReportedDensity = d
                        currentOnViewportSizeChanged(width.toFloat(), height.toFloat())
                        if (!surfaceAttached && holder.surface != null && holder.surface.isValid) {
                            surfaceAttached = true
                            NativeRendererBridge.nativeSurfaceCreated(holder.surface, width, height)
                        } else {
                            NativeRendererBridge.nativeSurfaceChanged(width, height, d)
                        }
                        currentOnSurfaceReady()
                    }

                    override fun surfaceDestroyed(holder: SurfaceHolder) {
                        cancelFlingPoll()
                        surfaceAttached = false
                        lastReportedW = -1
                        lastReportedH = -1
                        lastReportedDensity = -1f
                        if (NativeRendererBridge.isLoaded) {
                            NativeRendererBridge.nativeSurfaceDestroyed()
                        }
                    }
                }
                tag = callback to flingPollRunnable
                holder.addCallback(callback)

                // If the Activity already owns an active valid surface when factory executes, attach once.
                if (holder.surface != null && holder.surface.isValid && width > 1 && height > 1 && NativeRendererBridge.isLoaded) {
                    surfaceAttached = true
                    lastReportedW = width
                    lastReportedH = height
                    lastReportedDensity = uiDensity
                    currentOnViewportSizeChanged(width.toFloat(), height.toFloat())
                    NativeRendererBridge.nativeSurfaceCreated(holder.surface, width, height)
                    currentOnSurfaceReady()
                }

                var areaSelectActive = false
                val scaleDetector = ScaleGestureDetector(
                    context,
                    object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
                        override fun onScale(detector: ScaleGestureDetector): Boolean {
                            if (currentInputLocked || !NativeRendererBridge.isLoaded) return false
                            cancelFlingPoll()
                            NativeRendererBridge.nativeOnPinchZoom(detector.focusX, detector.scaleFactor)
                            if (NativeRendererBridge.nativeNeedsViewportRefresh()) {
                                currentOnViewportChanged()
                            }
                            return true
                        }
                    },
                )
                val gestureDetector = GestureDetector(
                    context,
                    object : GestureDetector.SimpleOnGestureListener() {
                        override fun onDown(e: MotionEvent): Boolean {
                            if (!currentInputLocked) {
                                cancelFlingPoll()
                                return true
                            }
                            return false
                        }

                        override fun onSingleTapConfirmed(e: MotionEvent): Boolean {
                            if (currentInputLocked) return false
                            currentOnTapHitTest(e.x, e.y)
                            return true
                        }

                        override fun onDoubleTap(e: MotionEvent): Boolean {
                            if (currentInputLocked || !NativeRendererBridge.isLoaded) return false
                            cancelFlingPoll()
                            NativeRendererBridge.nativeOnPinchZoom(e.x, 2.0f)
                            if (NativeRendererBridge.nativeNeedsViewportRefresh()) {
                                currentOnViewportChanged()
                            }
                            return true
                        }

                        override fun onLongPress(e: MotionEvent) {
                            if (!currentInputLocked && NativeRendererBridge.isLoaded) {
                                cancelFlingPoll()
                                areaSelectActive = true
                                NativeRendererBridge.nativeAreaSelect(
                                    NativeRendererBridge.AREA_SELECT_START,
                                    e.x,
                                    e.y,
                                )
                            }
                        }

                        override fun onScroll(
                            e1: MotionEvent?,
                            e2: MotionEvent,
                            distanceX: Float,
                            distanceY: Float,
                        ): Boolean {
                            if (currentInputLocked || !NativeRendererBridge.isLoaded) return false
                            if (areaSelectActive) {
                                NativeRendererBridge.nativeAreaSelect(
                                    NativeRendererBridge.AREA_SELECT_UPDATE,
                                    e2.x,
                                    e2.y,
                                )
                            } else {
                                // Android distanceX/distanceY is opposite finger delta; nativeOnPan expects (dx, dy).
                                NativeRendererBridge.nativeOnPan(-distanceX, -distanceY)
                                if (NativeRendererBridge.nativeNeedsViewportRefresh()) {
                                    currentOnViewportChanged()
                                }
                            }
                            return true
                        }

                        override fun onFling(
                            e1: MotionEvent?,
                            e2: MotionEvent,
                            velocityX: Float,
                            velocityY: Float,
                        ): Boolean {
                            if (!currentInputLocked && NativeRendererBridge.isLoaded && !areaSelectActive) {
                                NativeRendererBridge.nativeOnFling(velocityX, velocityY)
                                if (NativeRendererBridge.nativeNeedsViewportRefresh()) {
                                    currentOnViewportChanged()
                                }
                                startFlingPoll()
                            }
                            return true
                        }
                    },
                )

                setOnTouchListener { v, event ->
                    val action = event.actionMasked
                    if (currentInputLocked) {
                        cancelFlingPoll()
                        v.parent?.requestDisallowInterceptTouchEvent(false)
                        if (areaSelectActive) {
                            areaSelectActive = false
                            if (NativeRendererBridge.isLoaded) {
                                NativeRendererBridge.nativeAreaSelect(
                                    NativeRendererBridge.AREA_SELECT_CLEAR,
                                    event.x,
                                    event.y,
                                )
                            }
                        }
                        return@setOnTouchListener false
                    }
                    when (action) {
                        MotionEvent.ACTION_DOWN, MotionEvent.ACTION_MOVE -> {
                            v.parent?.requestDisallowInterceptTouchEvent(true)
                        }
                        MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                            v.parent?.requestDisallowInterceptTouchEvent(false)
                        }
                    }
                    scaleDetector.onTouchEvent(event)
                    if (!scaleDetector.isInProgress) {
                        gestureDetector.onTouchEvent(event)
                    }
                    if (areaSelectActive && (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL)) {
                        areaSelectActive = false
                        if (NativeRendererBridge.isLoaded) {
                            NativeRendererBridge.nativeAreaSelect(
                                NativeRendererBridge.AREA_SELECT_FINISH,
                                event.x,
                                event.y,
                            )
                        }
                    }
                    true
                }
            }
        },
        update = { view ->
            if (NativeRendererBridge.isLoaded) {
                NativeRendererBridge.nativeSetInputLocked(currentInputLocked)
            }
            view.isEnabled = !currentInputLocked
        },
        onRelease = { view ->
            (view.tag as? Pair<*, *>)?.let { pair ->
                (pair.second as? Runnable)?.let { runnable ->
                    view.removeCallbacks(runnable)
                }
                (pair.first as? SurfaceHolder.Callback)?.let { cb ->
                    view.holder.removeCallback(cb)
                }
            }
            view.tag = null
            view.parent?.requestDisallowInterceptTouchEvent(false)
            view.setOnTouchListener(null)
            if (NativeRendererBridge.isLoaded) {
                NativeRendererBridge.nativeSetInputLocked(false)
                NativeRendererBridge.nativeSurfaceDestroyed()
            }
        },
        )
    }
}
