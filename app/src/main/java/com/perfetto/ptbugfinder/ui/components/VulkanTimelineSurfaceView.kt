package com.perfetto.ptbugfinder.ui.components

import android.annotation.SuppressLint
import android.view.GestureDetector
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.viewinterop.AndroidView
import com.perfetto.ptbugfinder.nativebridge.NativeRendererBridge

/**
 * Pure Vulkan `SurfaceView` wrapper bound strictly to `NativeRendererBridge`.
 * Zero OpenGL ES / EGL surface calls; all gesture handling forwards straight to C++20 physics.
 *
 * Uses `rememberUpdatedState` so callbacks remain fresh across recompositions without tearing
 * down the underlying `SurfaceView`, and invokes `onSurfaceReady` immediately on `surfaceCreated`
 * / `surfaceChanged` so returning from SAF or switching tabs renders the active trace on frame 1.
 */
@SuppressLint("ClickableViewAccessibility")
@Composable
fun VulkanTimelineSurfaceView(
    modifier: Modifier = Modifier,
    onSurfaceReady: () -> Unit = {},
    onTapHitTest: (xPx: Float, yPx: Float) -> Unit = { _, _ -> },
    onViewportChanged: () -> Unit = {},
) {
    val currentOnSurfaceReady by rememberUpdatedState(onSurfaceReady)
    val currentOnTapHitTest by rememberUpdatedState(onTapHitTest)
    val currentOnViewportChanged by rememberUpdatedState(onViewportChanged)

    AndroidView(
        modifier = modifier.testTag("vulkan_timeline_surface"),
        factory = { context ->
            val uiDensity = context.resources.displayMetrics.density.coerceIn(1f, 6f)
            SurfaceView(context).apply {
                val callback = object : SurfaceHolder.Callback {
                    override fun surfaceCreated(holder: SurfaceHolder) {
                        if (NativeRendererBridge.isLoaded) {
                            NativeRendererBridge.nativeSurfaceCreated(
                                holder.surface,
                                width.coerceAtLeast(1),
                                height.coerceAtLeast(1),
                            )
                            currentOnSurfaceReady()
                        }
                    }

                    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                        if (NativeRendererBridge.isLoaded) {
                            val d = resources.displayMetrics.density.coerceIn(1f, 6f)
                            NativeRendererBridge.nativeSurfaceChanged(
                                width.coerceAtLeast(1),
                                height.coerceAtLeast(1),
                                d,
                            )
                            currentOnSurfaceReady()
                        }
                    }

                    override fun surfaceDestroyed(holder: SurfaceHolder) {
                        if (NativeRendererBridge.isLoaded) {
                            NativeRendererBridge.nativeSurfaceDestroyed()
                        }
                    }
                }
                tag = callback
                holder.addCallback(callback)

                // If the Activity already owns an active valid surface when factory executes, attach now.
                if (holder.surface != null && holder.surface.isValid && width > 0 && height > 0 && NativeRendererBridge.isLoaded) {
                    NativeRendererBridge.nativeSurfaceCreated(holder.surface, width, height)
                    NativeRendererBridge.nativeSurfaceChanged(width, height, uiDensity)
                    currentOnSurfaceReady()
                }

                var areaSelectActive = false
                val scaleDetector = ScaleGestureDetector(
                    context,
                    object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
                        override fun onScale(detector: ScaleGestureDetector): Boolean {
                            if (NativeRendererBridge.isLoaded) {
                                NativeRendererBridge.nativeOnPinchZoom(detector.focusX, detector.scaleFactor)
                                if (NativeRendererBridge.nativeNeedsViewportRefresh()) {
                                    currentOnViewportChanged()
                                }
                            }
                            return true
                        }
                    },
                )
                val gestureDetector = GestureDetector(
                    context,
                    object : GestureDetector.SimpleOnGestureListener() {
                        override fun onDown(e: MotionEvent): Boolean = true

                        override fun onSingleTapUp(e: MotionEvent): Boolean {
                            currentOnTapHitTest(e.x, e.y)
                            return true
                        }

                        override fun onLongPress(e: MotionEvent) {
                            if (NativeRendererBridge.isLoaded) {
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
                            if (!NativeRendererBridge.isLoaded) return false
                            if (areaSelectActive) {
                                NativeRendererBridge.nativeAreaSelect(
                                    NativeRendererBridge.AREA_SELECT_UPDATE,
                                    e2.x,
                                    e2.y,
                                )
                            } else {
                                NativeRendererBridge.nativeOnScroll(distanceX, distanceY)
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
                            if (NativeRendererBridge.isLoaded && !areaSelectActive) {
                                NativeRendererBridge.nativeOnFling(velocityX, velocityY)
                                if (NativeRendererBridge.nativeNeedsViewportRefresh()) {
                                    currentOnViewportChanged()
                                }
                            }
                            return true
                        }
                    },
                )

                setOnTouchListener { _, event ->
                    scaleDetector.onTouchEvent(event)
                    if (!scaleDetector.isInProgress) {
                        gestureDetector.onTouchEvent(event)
                    }
                    if (areaSelectActive && (event.actionMasked == MotionEvent.ACTION_UP || event.actionMasked == MotionEvent.ACTION_CANCEL)) {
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
        onRelease = { view ->
            if (NativeRendererBridge.isLoaded) {
                NativeRendererBridge.nativeSurfaceDestroyed()
            }
            (view.tag as? SurfaceHolder.Callback)?.let { cb ->
                view.holder.removeCallback(cb)
            }
            view.tag = null
            view.setOnTouchListener(null)
        },
    )
}
