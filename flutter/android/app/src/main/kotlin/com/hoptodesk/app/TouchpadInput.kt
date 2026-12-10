package com.hoptodesk.app

import android.os.Build
import android.view.InputDevice
import android.view.MotionEvent

internal fun normalizeTouchpadHover(event: MotionEvent): MotionEvent? {
    if (event.actionMasked != MotionEvent.ACTION_HOVER_MOVE ||
        event.source != InputDevice.SOURCE_MOUSE ||
        event.buttonState != 0 ||
        event.pointerCount != 1 ||
        event.getToolType(0) != MotionEvent.TOOL_TYPE_FINGER
    ) return null
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q &&
        event.classification != MotionEvent.CLASSIFICATION_NONE
    ) return null
    return asMouseEvent(event, event.action, event.buttonState)
}

internal fun normalizeTouchpadPress(event: MotionEvent): MotionEvent? {
    if (event.source != InputDevice.SOURCE_MOUSE ||
        event.pointerCount != 1 ||
        event.getToolType(0) != MotionEvent.TOOL_TYPE_FINGER ||
        event.device?.supportsSource(InputDevice.SOURCE_TOUCHPAD) != true
    ) return null

    val twoFingerPan = Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE &&
        event.classification == MotionEvent.CLASSIFICATION_TWO_FINGER_SWIPE
    if (twoFingerPan && event.buttonState != 0) return null
    if (!twoFingerPan && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q &&
        event.classification != MotionEvent.CLASSIFICATION_NONE
    ) return null

    val action = when (event.actionMasked) {
        MotionEvent.ACTION_DOWN, MotionEvent.ACTION_MOVE ->
            if (event.buttonState != 0 || twoFingerPan) event.actionMasked else return null
        MotionEvent.ACTION_UP ->
            if (event.buttonState == 0) event.actionMasked else return null
        MotionEvent.ACTION_CANCEL ->
            if (twoFingerPan) MotionEvent.ACTION_CANCEL else MotionEvent.ACTION_UP
        else -> return null
    }
    return asMouseEvent(event, action, if (action == MotionEvent.ACTION_UP) 0 else event.buttonState)
}

private fun asMouseEvent(event: MotionEvent, action: Int, buttonState: Int): MotionEvent {
    val pointer = MotionEvent.PointerProperties().apply {
        event.getPointerProperties(0, this)
        toolType = MotionEvent.TOOL_TYPE_MOUSE
    }
    val coordinates = MotionEvent.PointerCoords().apply {
        event.getPointerCoords(0, this)
    }
    return MotionEvent.obtain(
        event.downTime, event.eventTime, action, 1,
        arrayOf(pointer), arrayOf(coordinates), event.metaState, buttonState,
        event.xPrecision, event.yPrecision, event.deviceId, event.edgeFlags,
        event.source, event.flags
    )
}
