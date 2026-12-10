package com.hoptodesk.app

import android.content.Context
import android.content.pm.PackageManager
import android.hardware.input.InputManager
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.view.InputDevice
import android.view.InputEvent
import android.view.KeyCharacterMap
import android.view.KeyEvent as KeyEventAndroid
import android.view.MotionEvent
import android.view.ViewConfiguration
import hbb.KeyEventConverter
import hbb.MessageOuterClass.KeyEvent
import hbb.MessageOuterClass.KeyboardMode
import java.lang.reflect.InvocationTargetException
import java.lang.reflect.Method
import kotlin.math.max
import kotlin.math.sign

object SystemInput {

    private val INJECT_PERMISSIONS = listOf(
        "android.permission.INJECT_EVENTS",
        "android.permission.INJECT_EVENT"
    )

    private const val logTag = "system input"
    private const val MODE_ASYNC = 0
    private const val SWIPE_STEP_MS = 16L
    private const val VIRTUAL_DEVICE_ID = KeyCharacterMap.VIRTUAL_KEYBOARD

    private var inputManager: InputManager? = null
    private var injectMethod: Method? = null
    private var refused = false

    private var pointerDownTime = 0L
    private var pointerIsDown = false
    private var pointerX = 0
    private var pointerY = 0
    private var recentsTask: Runnable? = null
    private val mainHandler = Handler(Looper.getMainLooper())
    private val longPressMs =
        (ViewConfiguration.getTapTimeout() + ViewConfiguration.getLongPressTimeout()).toLong()

    val isAvailable: Boolean
        get() = injectMethod != null && !refused

    @Synchronized
    fun connect(context: Context) {
        if (injectMethod != null || refused) {
            return
        }
        val granted = INJECT_PERMISSIONS.firstOrNull {
            context.checkSelfPermission(it) == PackageManager.PERMISSION_GRANTED
        } ?: return
        try {
            val manager = context.getSystemService(Context.INPUT_SERVICE) as InputManager
            injectMethod = InputManager::class.java.getMethod(
                "injectInputEvent", InputEvent::class.java, Int::class.javaPrimitiveType
            )
            inputManager = manager
            Log.d(logTag, "input injection granted by the system: $granted")
        } catch (e: Exception) {
            Log.w(logTag, "input injection unavailable: $e")
            refused = true
        }
        syncRemoteInputAvailable()
    }

    @Synchronized
    fun onPointerInput(kind: Int, mask: Int, x: Int, y: Int): Boolean {
        if (!isAvailable) {
            return false
        }
        return when (kind) {
            0 -> onTouch(mask, x, y)
            1 -> onMouse(mask, x, y)
            else -> false
        }
    }

    private fun onTouch(mask: Int, x: Int, y: Int): Boolean {
        val scale = SCREEN_INFO.scale
        return when (mask) {
            TOUCH_PAN_START -> {
                pointerX = max(0, x) * scale
                pointerY = max(0, y) * scale
                pointerDown()
            }
            TOUCH_PAN_UPDATE -> {
                pointerX = max(0, pointerX - x * scale)
                pointerY = max(0, pointerY - y * scale)
                if (pointerIsDown) pointer(MotionEvent.ACTION_MOVE) else true
            }
            TOUCH_PAN_END -> {
                val sent = if (pointerIsDown) pointerUp() else true
                pointerX = max(0, x) * scale
                pointerY = max(0, y) * scale
                sent
            }
            else -> false
        }
    }

    private fun onMouse(mask: Int, x: Int, y: Int): Boolean {
        if (mask == 0 || mask == LEFT_MOVE) {
            pointerX = max(0, x) * SCREEN_INFO.scale
            pointerY = max(0, y) * SCREEN_INFO.scale
            return if (pointerIsDown) pointer(MotionEvent.ACTION_MOVE) else true
        }
        return when (mask) {
            LEFT_DOWN -> pointerDown()
            LEFT_UP -> if (pointerIsDown) pointerUp() else true
            RIGHT_UP -> longPress()
            BACK_UP -> key(KeyEventAndroid.KEYCODE_BACK)
            WHEEL_BUTTON_DOWN -> {
                recentsTask?.let { mainHandler.removeCallbacks(it) }
                val task = Runnable { onRecentsTimer() }
                recentsTask = task
                mainHandler.postDelayed(task, LONG_TAP_DELAY)
                true
            }
            WHEEL_BUTTON_UP -> {
                recentsTask?.let {
                    mainHandler.removeCallbacks(it)
                    recentsTask = null
                    key(KeyEventAndroid.KEYCODE_HOME)
                }
                true
            }
            WHEEL_DOWN -> scroll(-1f)
            WHEEL_UP -> scroll(1f)
            else -> {
                val ticks = wheelTicks(mask, x, y)
                if (ticks != 0) scroll(ticks.sign.toFloat()) else false
            }
        }
    }

    @Synchronized
    private fun onRecentsTimer() {
        if (recentsTask == null) {
            return
        }
        recentsTask = null
        key(KeyEventAndroid.KEYCODE_APP_SWITCH)
    }

    private fun wheelTicks(mask: Int, x: Int, y: Int): Int {
        if (mask and 7 != MOUSE_TYPE_WHEEL) {
            return 0
        }
        return when (mask shr 3) {
            0 -> y
            MOUSE_BUTTON_WHEEL -> if (y != 0) y else x
            else -> 0
        }
    }

    private fun pointerDown(): Boolean {
        if (pointerIsDown) {
            pointerIsDown = false
            pointer(MotionEvent.ACTION_CANCEL)
        }
        pointerDownTime = SystemClock.uptimeMillis()
        pointerIsDown = true
        return pointer(MotionEvent.ACTION_DOWN)
    }

    private fun pointerUp(): Boolean {
        pointerIsDown = false
        return pointer(MotionEvent.ACTION_UP)
    }

    private fun longPress(): Boolean {
        if (pointerIsDown || !pointerDown()) {
            return true
        }
        val downTime = pointerDownTime
        mainHandler.postDelayed({ releaseLongPress(downTime) }, longPressMs)
        return true
    }

    @Synchronized
    private fun releaseLongPress(downTime: Long) {
        if (pointerIsDown && pointerDownTime == downTime) {
            pointerUp()
        }
    }

    private fun pointer(action: Int): Boolean =
        touch(pointerDownTime, action, pointerX.toFloat(), pointerY.toFloat())

    private fun touch(downTime: Long, action: Int, x: Float, y: Float): Boolean {
        val event = MotionEvent.obtain(downTime, SystemClock.uptimeMillis(), action, x, y, 0)
        event.source = InputDevice.SOURCE_TOUCHSCREEN
        return try {
            inject(event)
        } finally {
            event.recycle()
        }
    }

    private fun scroll(amount: Float): Boolean {
        val now = SystemClock.uptimeMillis()
        val properties = arrayOf(MotionEvent.PointerProperties().apply {
            id = 0
            toolType = MotionEvent.TOOL_TYPE_MOUSE
        })
        val coords = arrayOf(MotionEvent.PointerCoords().apply {
            x = pointerX.toFloat()
            y = pointerY.toFloat()
            setAxisValue(MotionEvent.AXIS_VSCROLL, amount)
        })
        val event = MotionEvent.obtain(
            now, now, MotionEvent.ACTION_SCROLL, 1, properties, coords,
            0, 0, 1f, 1f, 0, 0, InputDevice.SOURCE_MOUSE, 0
        )
        return try {
            inject(event)
        } finally {
            event.recycle()
        }
    }

    @Synchronized
    fun onKeyEvent(data: ByteArray): Boolean {
        if (!isAvailable) {
            return false
        }
        val proto = try {
            KeyEvent.parseFrom(data)
        } catch (e: Exception) {
            Log.e(logTag, "key event parse failed: ${e.message}")
            return false
        }
        val isDown = proto.down || proto.press
        val text = when {
            proto.hasSeq() -> proto.seq
            proto.mode == KeyboardMode.Legacy && proto.hasChr() && isDown ->
                String(Character.toChars(proto.chr))
            else -> null
        }
        if (text != null) {
            return if (isDown) typeText(text) else true
        }
        val converted = KeyEventConverter.toAndroidKeyEvent(proto)
        if (converted.keyCode == 0) {
            return false
        }
        val now = SystemClock.uptimeMillis()
        if (!inject(keyEvent(now, converted.action, converted.keyCode, converted.metaState))) {
            return false
        }
        if (!proto.press) {
            return true
        }
        return inject(keyEvent(now, KeyEventAndroid.ACTION_UP, converted.keyCode, converted.metaState))
    }

    private fun keyEvent(time: Long, action: Int, code: Int, meta: Int) = KeyEventAndroid(
        time, time, action, code, 0, meta, VIRTUAL_DEVICE_ID, 0, 0, InputDevice.SOURCE_KEYBOARD
    )

    @Synchronized
    fun key(code: Int): Boolean {
        if (!isAvailable) {
            return false
        }
        val now = SystemClock.uptimeMillis()
        return inject(keyEvent(now, KeyEventAndroid.ACTION_DOWN, code, 0)) &&
            inject(keyEvent(now, KeyEventAndroid.ACTION_UP, code, 0))
    }

    @Synchronized
    fun typeText(text: String): Boolean {
        if (!isAvailable) {
            return false
        }
        val events = KeyCharacterMap.load(VIRTUAL_DEVICE_ID).getEvents(text.toCharArray())
            ?: return false
        val now = SystemClock.uptimeMillis()
        return events.all { inject(keyEvent(now, it.action, it.keyCode, it.metaState)) }
    }

    fun swipe(x1: Int, y1: Int, x2: Int, y2: Int, durationMs: Long): Boolean {
        if (!isAvailable || pointerIsDown) {
            return false
        }
        val downTime = SystemClock.uptimeMillis()
        if (!touch(downTime, MotionEvent.ACTION_DOWN, x1.toFloat(), y1.toFloat())) {
            return false
        }
        val steps = max(1L, durationMs / SWIPE_STEP_MS).toInt()
        for (step in 1..steps) {
            Thread.sleep(SWIPE_STEP_MS)
            val fraction = step.toFloat() / steps
            touch(
                downTime, MotionEvent.ACTION_MOVE,
                x1 + (x2 - x1) * fraction, y1 + (y2 - y1) * fraction
            )
        }
        return touch(downTime, MotionEvent.ACTION_UP, x2.toFloat(), y2.toFloat())
    }

    private fun inject(event: InputEvent): Boolean {
        val method = injectMethod ?: return false
        val manager = inputManager ?: return false
        return try {
            method.invoke(manager, event, MODE_ASYNC) as Boolean
        } catch (e: InvocationTargetException) {
            disable("injectInputEvent refused: ${e.targetException}")
            false
        } catch (e: Exception) {
            disable("injectInputEvent failed: $e")
            false
        }
    }

    private fun disable(reason: String) {
        Log.e(logTag, reason)
        refused = true
        pointerIsDown = false
        notifyRemoteInputState()
    }
}
