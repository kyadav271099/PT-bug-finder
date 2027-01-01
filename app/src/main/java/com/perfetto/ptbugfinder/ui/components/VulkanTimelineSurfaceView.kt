package com.perfetto.ptbugfinder.ui.components

import android.annotation.SuppressLint
import android.content.Context
import android.os.SystemClock
import android.util.AttributeSet
import android.view.GestureDetector
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import com.perfetto.ptbugfinder.PTBugFinderApp
import com.perfetto.ptbugfinder.nativebridge.NativeRendererBridge
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.abs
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
private const val SURFACE_SIZE_JITTER_PX = 2

/**
 * Plain pure-Vulkan `SurfaceView` hosted directly inside `RootCanvasHostLayout` (`FrameLayout`)
 * as a native sibling underneath `ComposeView` — ZERO Compose `AndroidView` wrapper.
 *
 * Touch gestures (`onScroll`, `onScale`, `onDoubleTap`, `onFling`, `onLongPress`) are dispatched
 * straight from `RootCanvasHostLayout.dispatchTouchEvent` into lock-free C++20 atomics,
 * bypassing `AndroidComposeView` completely with zero per-event allocations.
 */
@SuppressLint("ClickableViewAccessibility")
class VulkanTimelineSurfaceView @JvmOverloads constructor(
    context: Context,
    attrs: AttributeSet? = null,
    defStyleAttr: Int = 0,
) : SurfaceView(context, attrs, defStyleAttr),
    SurfaceHolder.Callback,
    View.OnAttachStateChangeListener {

    var onCanvasActionDown: () -> Unit = {}
    var onSurfaceReady: () -> Unit = {}
    var onTapHitTest: (xPx: Float, yPx: Float) -> Unit = { _, _ -> }
    var onViewportChanged: () -> Unit = {}
    var onViewportSizeChanged: (widthPx: Float, heightPx: Float) -> Unit = { _, _ -> }

    private val flingScope: CoroutineScope =
        CoroutineScope(SupervisorJob() + PTBugFinderApp.boundedComputeDispatcher)
    private val lastRefreshSignalMs: AtomicLong = AtomicLong(0L)
    private var flingJob: Job? = null
    private val flingBounds = LongArray(6)

    private var inputLocked: Boolean = true
    private var areaSelectActive: Boolean = false
    private var disallowInterceptRequested: Boolean = false
    private var surfaceAttached: Boolean = false
    private var lastReportedW: Int = -1
    private var lastReportedH: Int = -1
    private var lastReportedDensity: Float = -1f
    private var released: Boolean = false

    private val scaleDetector: ScaleGestureDetector
    private val gestureDetector: GestureDetector

    init {
        setWillNotDraw(true)
        setZOrderMediaOverlay(false)
        setZOrderOnTop(false)
        isEnabled = !inputLocked

        scaleDetector = ScaleGestureDetector(
            context,
            object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
                override fun onScale(detector: ScaleGestureDetector): Boolean {
                    if (inputLocked || !NativeRendererBridge.isLoaded) return false
                    stopFlingPoll()
                    NativeRendererBridge.nativeOnPinchZoom(detector.focusX, detector.scaleFactor)
                    signalViewportRefreshIfDue()
                    return true
                }
            },
        )

        gestureDetector = GestureDetector(
            context,
            object : GestureDetector.SimpleOnGestureListener() {
                override fun onDown(e: MotionEvent): Boolean {
                    if (!inputLocked) {
                        stopFlingPoll()
                        return true
                    }
                    return false
                }

                override fun onSingleTapConfirmed(e: MotionEvent): Boolean {
                    if (inputLocked) return false
                    performClick()
                    onTapHitTest(e.x, e.y)
                    return true
                }

                override fun onDoubleTap(e: MotionEvent): Boolean {
                    if (inputLocked || !NativeRendererBridge.isLoaded) return false
                    stopFlingPoll()
                    NativeRendererBridge.nativeOnPinchZoom(e.x, 2.0f)
                    signalViewportRefreshIfDue()
                    return true
                }

                override fun onLongPress(e: MotionEvent) {
                    if (!inputLocked && NativeRendererBridge.isLoaded) {
                        stopFlingPoll()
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
                    if (inputLocked || !NativeRendererBridge.isLoaded) return false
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
                    if (!inputLocked && NativeRendererBridge.isLoaded && !areaSelectActive) {
                        NativeRendererBridge.nativeOnFling(velocityX, velocityY)
                        signalViewportRefreshIfDue()
                        startFlingPoll()
                    }
                    return true
                }
            },
        )

        addOnAttachStateChangeListener(this)
        holder.addCallback(this)

        if (holder.surface != null && holder.surface.isValid && width > 1 && height > 1 && NativeRendererBridge.isLoaded) {
            attachCurrentSurface(holder, width, height)
        }
    }

    fun setInputLocked(locked: Boolean) {
        if (inputLocked == locked) return
        inputLocked = locked
        if (locked) {
            stopFlingPoll()
            if (areaSelectActive) {
                areaSelectActive = false
                if (NativeRendererBridge.isLoaded) {
                    NativeRendererBridge.nativeAreaSelect(
                        NativeRendererBridge.AREA_SELECT_CLEAR,
                        0f,
                        0f,
                    )
                }
            }
        }
        if (NativeRendererBridge.isLoaded) {
            NativeRendererBridge.nativeSetInputLocked(locked)
        }
        isEnabled = !locked
    }

    fun stopFlingPoll() {
        flingJob?.cancel()
        flingJob = null
    }

    fun release() {
        if (released) return
        released = true
        stopFlingPoll()
        flingScope.cancel()
        removeOnAttachStateChangeListener(this)
        holder.removeCallback(this)
        parent?.requestDisallowInterceptTouchEvent(false)
        if (NativeRendererBridge.isLoaded) {
            NativeRendererBridge.nativeSetInputLocked(false)
            NativeRendererBridge.nativeDetachSurface()
        }
        surfaceAttached = false
    }

    override fun performClick(): Boolean {
        super.performClick()
        return true
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        val action = event.actionMasked
        if (action == MotionEvent.ACTION_DOWN) {
            onCanvasActionDown()
        }
        if (inputLocked) {
            stopFlingPoll()
            if (disallowInterceptRequested) {
                disallowInterceptRequested = false
                parent?.requestDisallowInterceptTouchEvent(false)
            }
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
            return false
        }
        // Keep Android's default vsync-batched MotionEvent delivery (NO requestUnbufferedDispatch)
        // and only walk ViewParent once on ACTION_DOWN / UP / CANCEL — zero work on ACTION_MOVE.
        if (action == MotionEvent.ACTION_DOWN) {
            if (!disallowInterceptRequested) {
                disallowInterceptRequested = true
                parent?.requestDisallowInterceptTouchEvent(true)
            }
        } else if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL) {
            if (disallowInterceptRequested) {
                disallowInterceptRequested = false
                parent?.requestDisallowInterceptTouchEvent(false)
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
                lastRefreshSignalMs.set(SystemClock.uptimeMillis())
                onViewportChanged()
            }
        }
        return true
    }

    override fun onViewAttachedToWindow(v: View) = Unit

    override fun onViewDetachedFromWindow(v: View) {
        stopFlingPoll()
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        if (released || !NativeRendererBridge.isLoaded) return
        val w = width.coerceAtLeast(1)
        val h = height.coerceAtLeast(1)
        if (!surfaceAttached && holder.surface != null && holder.surface.isValid) {
            attachCurrentSurface(holder, w, h)
        }
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        if (released || !NativeRendererBridge.isLoaded) return
        if (width <= 1 || height <= 1) return
        val d = resources.displayMetrics.density.coerceIn(1f, 6f)
        // Ignore spurious WindowInsets/IME <= 2 px jitter so Flamegraph/Timeline never churns.
        if (surfaceAttached &&
            abs(width - lastReportedW) <= SURFACE_SIZE_JITTER_PX &&
            abs(height - lastReportedH) <= SURFACE_SIZE_JITTER_PX &&
            d == lastReportedDensity
        ) {
            return
        }
        lastReportedW = width
        lastReportedH = height
        lastReportedDensity = d
        onViewportSizeChanged(width.toFloat(), height.toFloat())
        if (!surfaceAttached && holder.surface != null && holder.surface.isValid) {
            surfaceAttached = true
            NativeRendererBridge.nativeSurfaceCreated(holder.surface, width, height)
        } else {
            NativeRendererBridge.nativeSurfaceChanged(width, height, d)
        }
        onSurfaceReady()
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        stopFlingPoll()
        surfaceAttached = false
        lastReportedW = -1
        lastReportedH = -1
        lastReportedDensity = -1f
        lastRefreshSignalMs.set(0L)
        if (NativeRendererBridge.isLoaded) {
            NativeRendererBridge.nativeSurfaceDestroyed()
        }
    }

    private fun attachCurrentSurface(holder: SurfaceHolder, w: Int, h: Int) {
        val d = resources.displayMetrics.density.coerceIn(1f, 6f)
        if (w > 1 && h > 1) {
            lastReportedW = w
            lastReportedH = h
            lastReportedDensity = d
            onViewportSizeChanged(w.toFloat(), h.toFloat())
        }
        surfaceAttached = true
        NativeRendererBridge.nativeSurfaceCreated(holder.surface, w, h)
        onSurfaceReady()
    }

    private fun signalViewportRefreshIfDue(alreadyConfirmed: Boolean = false) {
        val now = SystemClock.uptimeMillis()
        val prev = lastRefreshSignalMs.get()
        if (now - prev < VIEWPORT_REFRESH_THROTTLE_MS) {
            return
        }
        if (alreadyConfirmed || NativeRendererBridge.nativeNeedsViewportRefresh()) {
            if (lastRefreshSignalMs.compareAndSet(prev, now)) {
                onViewportChanged()
            }
        }
    }

    private fun startFlingPoll() {
        stopFlingPoll()
        flingJob = flingScope.launch {
            var stableTicks = 0
            var lastStartNs = Long.MIN_VALUE
            var lastEndNs = Long.MIN_VALUE
            var lastScrollBits = Long.MIN_VALUE
            repeat(FLING_POLL_MAX_TICKS) {
                delay(FLING_POLL_INTERVAL_MS)
                if (!isActive || released || !isAttachedToWindow || !NativeRendererBridge.isLoaded || inputLocked) {
                    return@launch
                }
                NativeRendererBridge.nativeGetViewportWindow(flingBounds)
                val startNs = flingBounds[0]
                val endNs = flingBounds[1]
                val scrollBits = flingBounds[2]
                if (flingBounds[5] != 0L) {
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
}
