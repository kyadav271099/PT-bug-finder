package com.perfetto.ptbugfinder.ui.components

import android.annotation.SuppressLint
import android.os.SystemClock
import android.view.GestureDetector
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.viewinterop.AndroidView
import com.perfetto.ptbugfinder.PTBugFinderApp
import com.perfetto.ptbugfinder.nativebridge.NativeRendererBridge
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

private const val VIEWPORT_REFRESH_THROTTLE_MS = 32L
private const val FLING_POLL_INTERVAL_MS = 48L
private const val FLING_POLL_MAX_TICKS = 31 // ~1.5 s max momentum polling off the main thread.
private const val FLING_STABLE_TICKS_TO_STOP = 3

/**
 * Single permanent pure-Vulkan `SurfaceView` wrapper bound strictly to `NativeRendererBridge`.
 *
 * Mounted unconditionally once in `MainActivity` across all tabs (`setZOrderOnTop(false)` and
 * `setZOrderMediaOverlay(false)`) so opaque Compose tab containers cleanly cover it without
 * destroying the underlying `Surface` or rebuilding the swapchain.
 *
 * Gesture deltas (`onScroll`, `onScale`, `onDoubleTap`, `onFling`) forward straight to lock-free
 * C++20 atomics with zero per-event allocations and throttle viewport refresh signals to at most
 * once every 32 ms. Inertial fling polling runs exclusively on the shared bounded compute
 * dispatcher (zero main-thread `postDelayed` loops) and cancels cleanly on touch, lock, or detach.
 */
@SuppressLint("ClickableViewAccessibility")
@Composable
fun VulkanTimelineSurfaceView(
    modifier: Modifier = Modifier,
    rendererKey: Long = 1L,
    inputLocked: Boolean = false,
    onCanvasActionDown: () -> Unit = {},
    onSurfaceReady: () -> Unit = {},
    onTapHitTest: (xPx: Float, yPx: Float) -> Unit = { _, _ -> },
    onViewportChanged: () -> Unit = {},
    onViewportSizeChanged: (widthPx: Float, heightPx: Float) -> Unit = { _, _ -> },
) {
    val currentInputLocked by rememberUpdatedState(inputLocked)
    val currentOnCanvasActionDown by rememberUpdatedState(onCanvasActionDown)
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
                    setZOrderMediaOverlay(false)
                    setZOrderOnTop(false)

                    val holderState = SurfaceViewState()
                    var lastReportedW = -1
                    var lastReportedH = -1
                    var lastReportedDensity = -1f
                    var surfaceAttached = false

                    fun signalViewportRefreshIfDue(alreadyConfirmed: Boolean = false) {
                        val now = SystemClock.uptimeMillis()
                        val prev = holderState.lastRefreshSignalMs.get()
                        if (now - prev < VIEWPORT_REFRESH_THROTTLE_MS) {
                            return
                        }
                        if (alreadyConfirmed || NativeRendererBridge.nativeNeedsViewportRefresh()) {
                            if (holderState.lastRefreshSignalMs.compareAndSet(prev, now)) {
                                currentOnViewportChanged()
                            }
                        }
                    }

                    fun cancelFlingPoll() {
                        holderState.cancelFlingPoll()
                    }

                    fun startFlingPoll() {
                        holderState.cancelFlingPoll()
                        val bounds = LongArray(6)
                        holderState.flingJob = holderState.flingScope.launch {
                            var stableTicks = 0
                            var lastStartNs = Long.MIN_VALUE
                            var lastEndNs = Long.MIN_VALUE
                            var lastScrollBits = Long.MIN_VALUE
                            repeat(FLING_POLL_MAX_TICKS) {
                                delay(FLING_POLL_INTERVAL_MS)
                                if (!isActive || !isAttachedToWindow || !NativeRendererBridge.isLoaded || currentInputLocked) {
                                    return@launch
                                }
                                NativeRendererBridge.nativeGetViewportWindow(bounds)
                                val startNs = bounds[0]
                                val endNs = bounds[1]
                                val scrollBits = bounds[2]
                                if (bounds[5] != 0L) {
                                    signalViewportRefreshIfDue(alreadyConfirmed = true)
                                }
                                if (startNs == lastStartNs && endNs == lastEndNs && scrollBits == lastScrollBits) {
                                    stableTicks++
                                    if (stableTicks >= FLING_STABLE_TICKS_TO_STOP) {
                                        return@launch
                                    }
                                } else {
                                    stableTicks = 0
                                    lastStartNs = startNs
                                    lastEndNs = endNs
                                    lastScrollBits = scrollBits
                                }
                            }
                        }
                    }

                    val attachListener = object : View.OnAttachStateChangeListener {
                        override fun onViewAttachedToWindow(v: View) = Unit

                        override fun onViewDetachedFromWindow(v: View) {
                            cancelFlingPoll()
                        }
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
                            holderState.lastRefreshSignalMs.set(0L)
                            if (NativeRendererBridge.isLoaded) {
                                NativeRendererBridge.nativeSurfaceDestroyed()
                            }
                        }
                    }

                    holderState.callback = callback
                    holderState.attachListener = attachListener
                    holderState.lastInputLocked = currentInputLocked
                    tag = holderState
                    addOnAttachStateChangeListener(attachListener)
                    holder.addCallback(callback)

                    // Attach immediately if a valid surface already exists when the factory executes.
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
                                signalViewportRefreshIfDue()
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
                                signalViewportRefreshIfDue()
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
                                    signalViewportRefreshIfDue()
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
                                    signalViewportRefreshIfDue()
                                    startFlingPoll()
                                }
                                return true
                            }
                        },
                    )

                    setOnTouchListener { v, event ->
                        val action = event.actionMasked
                        if (action == MotionEvent.ACTION_DOWN) {
                            // Dismiss lingering search/filter focus & cursor popup even when input is locked.
                            currentOnCanvasActionDown()
                        }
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
                        if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL) {
                            if (areaSelectActive) {
                                areaSelectActive = false
                                if (NativeRendererBridge.isLoaded) {
                                    NativeRendererBridge.nativeAreaSelect(
                                        NativeRendererBridge.AREA_SELECT_FINISH,
                                        event.x,
                                        event.y,
                                    )
                                }
                            } else if (NativeRendererBridge.isLoaded && NativeRendererBridge.nativeNeedsViewportRefresh()) {
                                // Flush any trailing refresh that fell inside the 32 ms drag throttle window.
                                holderState.lastRefreshSignalMs.set(SystemClock.uptimeMillis())
                                currentOnViewportChanged()
                            }
                        }
                        true
                    }
                }
            },
            update = { view ->
                val stateTag = view.tag as? SurfaceViewState
                val locked = currentInputLocked
                if (stateTag == null || stateTag.lastInputLocked != locked) {
                    stateTag?.lastInputLocked = locked
                    if (locked) {
                        stateTag?.cancelFlingPoll()
                    }
                    if (NativeRendererBridge.isLoaded) {
                        NativeRendererBridge.nativeSetInputLocked(locked)
                    }
                    view.isEnabled = !locked
                }
            },
            onRelease = { view ->
                val stateTag = view.tag as? SurfaceViewState
                stateTag?.cancelFlingPoll()
                stateTag?.flingScope?.cancel()
                stateTag?.attachListener?.let { view.removeOnAttachStateChangeListener(it) }
                stateTag?.callback?.let { view.holder.removeCallback(it) }
                view.tag = null
                view.parent?.requestDisallowInterceptTouchEvent(false)
                view.setOnTouchListener(null)
                if (NativeRendererBridge.isLoaded) {
                    NativeRendererBridge.nativeSetInputLocked(false)
                    NativeRendererBridge.nativeDetachSurface()
                }
            },
        )
    }
}

private class SurfaceViewState {
    val flingScope: CoroutineScope = CoroutineScope(SupervisorJob() + PTBugFinderApp.boundedComputeDispatcher)
    val lastRefreshSignalMs: AtomicLong = AtomicLong(0L)
    var flingJob: Job? = null
    var callback: SurfaceHolder.Callback? = null
    var attachListener: View.OnAttachStateChangeListener? = null
    var lastInputLocked: Boolean = false

    fun cancelFlingPoll() {
        flingJob?.cancel()
        flingJob = null
    }
}
