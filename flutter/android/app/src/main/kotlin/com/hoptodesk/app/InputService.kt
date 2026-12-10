package com.hoptodesk.app

/**
 * Handle remote input and dispatch android gesture
 *
 * Inspired by [droidVNC-NG] https://github.com/bk138/droidVNC-NG
 */

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.content.Intent
import android.graphics.Path
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.widget.EditText
import android.view.accessibility.AccessibilityEvent
import android.view.ViewGroup.LayoutParams
import android.view.accessibility.AccessibilityNodeInfo
import android.view.KeyEvent as KeyEventAndroid
import android.view.KeyCharacterMap
import android.view.ViewConfiguration
import android.graphics.Rect
import android.media.AudioManager
import android.accessibilityservice.AccessibilityServiceInfo
import android.accessibilityservice.AccessibilityServiceInfo.FLAG_INPUT_METHOD_EDITOR
import android.accessibilityservice.AccessibilityServiceInfo.FLAG_RETRIEVE_INTERACTIVE_WINDOWS
import android.view.inputmethod.EditorInfo
import androidx.annotation.RequiresApi
import java.util.*
import java.lang.Character
import kotlin.math.abs
import kotlin.math.max
import hbb.MessageOuterClass.KeyEvent
import hbb.MessageOuterClass.KeyboardMode
import hbb.MessageOuterClass.ControlKey
import hbb.KeyEventConverter
import java.text.DecimalFormatSymbols

// const val BUTTON_UP = 2
// const val BUTTON_BACK = 0x08

const val LEFT_DOWN = 9
const val LEFT_MOVE = 8
const val LEFT_UP = 10
const val RIGHT_UP = 18
// (BUTTON_BACK << 3) | BUTTON_UP
const val BACK_UP = 66
const val WHEEL_BUTTON_DOWN = 33
const val WHEEL_BUTTON_UP = 34
const val WHEEL_DOWN = 523331
const val WHEEL_UP = 963
const val MOUSE_TYPE_WHEEL = 3
const val MOUSE_BUTTON_WHEEL = 4
const val MOUSE_WHEEL_STEP = 90

const val TOUCH_SCALE_START = 1
const val TOUCH_SCALE = 2
const val TOUCH_SCALE_END = 3
const val TOUCH_PAN_START = 4
const val TOUCH_PAN_UPDATE = 5
const val TOUCH_PAN_END = 6

const val WHEEL_STEP = 120
const val WHEEL_DURATION = 50L
const val LONG_TAP_DELAY = 200L

class InputService : AccessibilityService() {

    companion object {
        var ctx: InputService? = null
        val isOpen: Boolean
            get() = ctx != null
    }

    private val logTag = "input service"
    private var leftIsDown = false
    private var touchPath = Path()
    private var stroke: GestureDescription.StrokeDescription? = null
    private var lastTouchGestureStartTime = 0L
    private var mouseX = 0
    private var mouseY = 0
    private var timer = Timer()
    private var recentActionTask: TimerTask? = null
    // 100(tap timeout) + 400(long press timeout)
    private val longPressDuration = ViewConfiguration.getTapTimeout().toLong() + ViewConfiguration.getLongPressTimeout().toLong()

    private val wheelActionsQueue = LinkedList<GestureDescription>()
    private var isWheelActionsPolling = false
    private var isWaitingLongPress = false
    private val mainHandler = Handler(Looper.getMainLooper())

    private var fakeEditTextForTextStateCalculation: EditText? = null

    private var lastX = 0
    private var lastY = 0

    private val volumeController: VolumeController by lazy { VolumeController(applicationContext.getSystemService(AUDIO_SERVICE) as AudioManager) }

    @RequiresApi(Build.VERSION_CODES.N)
    fun onMouseInput(mask: Int, _x: Int, _y: Int) {
        val x = max(0, _x)
        val y = max(0, _y)

        if (mask == 0 || mask == LEFT_MOVE) {
            val oldX = mouseX
            val oldY = mouseY
            mouseX = x * SCREEN_INFO.scale
            mouseY = y * SCREEN_INFO.scale
            if (isWaitingLongPress) {
                val delta = abs(oldX - mouseX) + abs(oldY - mouseY)
                Log.d(logTag,"delta:$delta")
                if (delta > 8) {
                    isWaitingLongPress = false
                }
            }
        }

        // left button down, was up
        if (mask == LEFT_DOWN) {
            isWaitingLongPress = true
            mainHandler.postDelayed({
                if (isWaitingLongPress) {
                    isWaitingLongPress = false
                    continueGesture(mouseX, mouseY)
                }
            }, longPressDuration)

            leftIsDown = true
            startGesture(mouseX, mouseY)
            return
        }

        // left down, was down
        if (leftIsDown) {
            continueGesture(mouseX, mouseY)
        }

        // left up, was down
        if (mask == LEFT_UP) {
            if (leftIsDown) {
                leftIsDown = false
                isWaitingLongPress = false
                endGesture(mouseX, mouseY)
                return
            }
        }

        if (mask == RIGHT_UP) {
            longPress(mouseX, mouseY)
            return
        }

        if (mask == BACK_UP) {
            performGlobalAction(GLOBAL_ACTION_BACK)
            return
        }

        // long WHEEL_BUTTON_DOWN -> GLOBAL_ACTION_RECENTS
        if (mask == WHEEL_BUTTON_DOWN) {
            timer.purge()
            recentActionTask = object : TimerTask() {
                override fun run() {
                    performGlobalAction(GLOBAL_ACTION_RECENTS)
                    recentActionTask = null
                }
            }
            timer.schedule(recentActionTask, LONG_TAP_DELAY)
        }

        // wheel button up
        if (mask == WHEEL_BUTTON_UP) {
            if (recentActionTask != null) {
                recentActionTask!!.cancel()
                performGlobalAction(GLOBAL_ACTION_HOME)
            }
            return
        }

        val wheelTicks = wheelTicks(mask, _x, _y)
        if (wheelTicks != 0) {
            if (mouseY < MOUSE_WHEEL_STEP) {
                return
            }
            val path = Path()
            path.moveTo(mouseX.toFloat(), mouseY.toFloat())
            val deltaY = if (wheelTicks < 0) -MOUSE_WHEEL_STEP else MOUSE_WHEEL_STEP
            path.lineTo(mouseX.toFloat(), (mouseY + deltaY).toFloat())
            val stroke = GestureDescription.StrokeDescription(
                path,
                0,
                WHEEL_DURATION
            )
            val builder = GestureDescription.Builder()
            builder.addStroke(stroke)
            wheelActionsQueue.offer(builder.build())
            consumeWheelActions()
            return
        }

        if (mask == WHEEL_DOWN) {
            if (mouseY < WHEEL_STEP) {
                return
            }
            val path = Path()
            path.moveTo(mouseX.toFloat(), mouseY.toFloat())
            path.lineTo(mouseX.toFloat(), (mouseY - WHEEL_STEP).toFloat())
            val stroke = GestureDescription.StrokeDescription(
                path,
                0,
                WHEEL_DURATION
            )
            val builder = GestureDescription.Builder()
            builder.addStroke(stroke)
            wheelActionsQueue.offer(builder.build())
            consumeWheelActions()

        }

        if (mask == WHEEL_UP) {
            if (mouseY < WHEEL_STEP) {
                return
            }
            val path = Path()
            path.moveTo(mouseX.toFloat(), mouseY.toFloat())
            path.lineTo(mouseX.toFloat(), (mouseY + WHEEL_STEP).toFloat())
            val stroke = GestureDescription.StrokeDescription(
                path,
                0,
                WHEEL_DURATION
            )
            val builder = GestureDescription.Builder()
            builder.addStroke(stroke)
            wheelActionsQueue.offer(builder.build())
            consumeWheelActions()
        }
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

    fun performGlobalActionByName(name: String) {
        val action = when (name.lowercase()) {
            "home" -> GLOBAL_ACTION_HOME
            "back" -> GLOBAL_ACTION_BACK
            "recents" -> GLOBAL_ACTION_RECENTS
            "notifications" -> GLOBAL_ACTION_NOTIFICATIONS
            "quick_settings" -> GLOBAL_ACTION_QUICK_SETTINGS
            "lock_screen" -> if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) GLOBAL_ACTION_LOCK_SCREEN else GLOBAL_ACTION_HOME
            else -> GLOBAL_ACTION_HOME
        }
        try {
            performGlobalAction(action)
        } catch (e: Exception) {
            Log.e(logTag, "performGlobalActionByName error: $e")
        }
    }

    @RequiresApi(Build.VERSION_CODES.N)
    fun onTouchInput(mask: Int, _x: Int, _y: Int) {
        when (mask) {
            TOUCH_PAN_UPDATE -> {
                mouseX -= _x * SCREEN_INFO.scale
                mouseY -= _y * SCREEN_INFO.scale
                mouseX = max(0, mouseX);
                mouseY = max(0, mouseY);
                continueGesture(mouseX, mouseY)
            }
            TOUCH_PAN_START -> {
                mouseX = max(0, _x) * SCREEN_INFO.scale
                mouseY = max(0, _y) * SCREEN_INFO.scale
                startGesture(mouseX, mouseY)
            }
            TOUCH_PAN_END -> {
                endGesture(mouseX, mouseY)
                mouseX = max(0, _x) * SCREEN_INFO.scale
                mouseY = max(0, _y) * SCREEN_INFO.scale
            }
            else -> {}
        }
    }

    @RequiresApi(Build.VERSION_CODES.N)
    private fun consumeWheelActions() {
        if (isWheelActionsPolling) {
            return
        } else {
            isWheelActionsPolling = true
        }
        wheelActionsQueue.poll()?.let {
            dispatchGesture(it, null, null)
            timer.purge()
            timer.schedule(object : TimerTask() {
                override fun run() {
                    isWheelActionsPolling = false
                    consumeWheelActions()
                }
            }, WHEEL_DURATION + 10)
        } ?: let {
            isWheelActionsPolling = false
            return
        }
    }

    @RequiresApi(Build.VERSION_CODES.N)
    private fun performClick(x: Int, y: Int, duration: Long) {
        val path = Path()
        path.moveTo(x.toFloat(), y.toFloat())
        try {
            val longPressStroke = GestureDescription.StrokeDescription(path, 0, duration)
            val builder = GestureDescription.Builder()
            builder.addStroke(longPressStroke)
            Log.d(logTag, "performClick x:$x y:$y time:$duration")
            dispatchGesture(builder.build(), null, null)
        } catch (e: Exception) {
            Log.e(logTag, "performClick, error:$e")
        }
    }

    @RequiresApi(Build.VERSION_CODES.N)
    private fun longPress(x: Int, y: Int) {
        performClick(x, y, longPressDuration)
    }

    @Synchronized
    private fun startGesture(x: Int, y: Int) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            touchPath.reset()
        } else {
            touchPath = Path()
        }
        touchPath.moveTo(x.toFloat(), y.toFloat())
        lastTouchGestureStartTime = System.currentTimeMillis()
        lastX = x
        lastY = y
    }

    @RequiresApi(Build.VERSION_CODES.N)
    private fun doDispatchGesture(x: Int, y: Int, willContinue: Boolean) {
        touchPath.lineTo(x.toFloat(), y.toFloat())
        var duration = System.currentTimeMillis() - lastTouchGestureStartTime
        if (duration <= 0) {
            duration = 1
        }
        try {
            if (stroke == null) {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    stroke = GestureDescription.StrokeDescription(
                        touchPath,
                        0,
                        duration,
                        willContinue
                    )
                } else {
                    stroke = GestureDescription.StrokeDescription(
                        touchPath,
                        0,
                        duration
                    )
                }
            } else {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    stroke = stroke?.continueStroke(touchPath, 0, duration, willContinue)
                } else {
                    stroke = null
                    stroke = GestureDescription.StrokeDescription(
                        touchPath,
                        0,
                        duration
                    )
                }
            }
            stroke?.let {
                val builder = GestureDescription.Builder()
                builder.addStroke(it)
                Log.d(logTag, "doDispatchGesture x:$x y:$y time:$duration")
                dispatchGesture(builder.build(), null, null)
            }
        } catch (e: Exception) {
            Log.e(logTag, "doDispatchGesture, willContinue:$willContinue, error:$e")
        }
    }

    @RequiresApi(Build.VERSION_CODES.N)
    @Synchronized
    private fun continueGesture(x: Int, y: Int) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            doDispatchGesture(x, y, true)
            touchPath.reset()
            touchPath.moveTo(x.toFloat(), y.toFloat())
            lastTouchGestureStartTime = System.currentTimeMillis()
            lastX = x
            lastY = y
        } else {
            touchPath.lineTo(x.toFloat(), y.toFloat())
        }
    }

    @RequiresApi(Build.VERSION_CODES.N)
    private fun endGestureBelowO(x: Int, y: Int) {
        try {
            touchPath.lineTo(x.toFloat(), y.toFloat())
            var duration = System.currentTimeMillis() - lastTouchGestureStartTime
            if (duration <= 0) {
                duration = 1
            }
            val stroke = GestureDescription.StrokeDescription(
                touchPath,
                0,
                duration
            )
            val builder = GestureDescription.Builder()
            builder.addStroke(stroke)
            Log.d(logTag, "end gesture x:$x y:$y time:$duration")
            dispatchGesture(builder.build(), null, null)
        } catch (e: Exception) {
            Log.e(logTag, "endGesture error:$e")
        }
    }

    @RequiresApi(Build.VERSION_CODES.N)
    @Synchronized
    private fun endGesture(x: Int, y: Int) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            doDispatchGesture(x, y, false)
            touchPath.reset()
            stroke = null
        } else {
            endGestureBelowO(x, y)
        }
    }

    @RequiresApi(Build.VERSION_CODES.N)
    fun onKeyEvent(data: ByteArray) {
        val keyEvent = KeyEvent.parseFrom(data)
        val keyboardMode = keyEvent.getMode()

        var textToCommit: String? = null
        val isDown = keyEvent.getDown() || keyEvent.getPress()
        trackHeldModifier(keyEvent)

        clipboardShortcutFor(keyEvent, keyboardMode)?.let { shortcut ->
            if (isDown) {
                Handler(Looper.getMainLooper()).post { performClipboardShortcut(shortcut) }
            }
            return
        }

        commandShortcutFor(keyEvent, keyboardMode, isDown)?.let { event ->
            sendCommandShortcut(event, keyEvent.getPress())
            return
        }

        val numpadText = numpadTextFor(keyEvent)

        // [down] indicates the key's state(down or up).
        // [press] indicates a click event(down and up).
        // https://github.com/rustdesk/rustdesk/blob/3a7594755341f023f56fa4b6a43b60d6b47df88d/flutter/lib/models/input_model.dart#L688
        if (numpadText != null) {
            if (!isDown) {
                return
            }
            textToCommit = numpadText
        } else if (keyEvent.hasSeq()) {
            textToCommit = keyEvent.getSeq()
        } else if (keyboardMode == KeyboardMode.Legacy) {
            if (keyEvent.hasChr() && (keyEvent.getDown() || keyEvent.getPress())) {
                val chr = keyEvent.getChr()
                if (chr != null) {
                    textToCommit = String(Character.toChars(chr))
                }
            }
        } else if (keyboardMode == KeyboardMode.Translate) {
        } else {
        }


        var ke: KeyEventAndroid? = null
        if (Build.VERSION.SDK_INT < 33 || textToCommit == null) {
            ke = withHeldModifiers(keyEvent, KeyEventConverter.toAndroidKeyEvent(keyEvent))
        }
        ke?.let { event ->
            if (tryHandleVolumeKeyEvent(event)) {
                return
            } else if (tryHandlePowerKeyEvent(event)) {
                return
            }
        }

        if (Build.VERSION.SDK_INT >= 33) {
            try {
                getInputMethod()?.let { inputMethod ->
                    inputMethod.getCurrentInputConnection()?.let { inputConnection ->
                        if (textToCommit != null) {
                            textToCommit?.let { text ->
                                inputConnection.commitText(text, 1, null)
                            }
                        } else {
                            ke?.let { event ->
                                inputConnection.sendKeyEvent(event)
                                if (keyEvent.getPress()) {
                                    val actionUpEvent = KeyEventAndroid(KeyEventAndroid.ACTION_UP, event.keyCode)
                                    inputConnection.sendKeyEvent(actionUpEvent)
                                }
                            }
                        }
                    }
                }
            } catch (e: Exception) {
                Log.e(logTag, "InputMethod error: ${e.message}")
            }
        } else {
            val handler = Handler(Looper.getMainLooper())
            handler.post {
                ke?.let { event ->
                    val possibleNodes = possibleAccessibiltyNodes()
                    for (item in possibleNodes) {
                        val success = trySendKeyEvent(event, item, textToCommit)
                        if (success) {
                            if (keyEvent.getPress()) {
                                val actionUpEvent = KeyEventAndroid(KeyEventAndroid.ACTION_UP, event.keyCode)
                                trySendKeyEvent(actionUpEvent, item, textToCommit)
                            }
                            break
                        }
                    }
                }
            }
        }
    }

    private enum class ClipboardShortcut(val nodeAction: Int, val menuId: Int) {
        SELECT_ALL(AccessibilityNodeInfo.ACTION_SET_SELECTION, android.R.id.selectAll),
        COPY(AccessibilityNodeInfo.ACTION_COPY, android.R.id.copy),
        CUT(AccessibilityNodeInfo.ACTION_CUT, android.R.id.cut),
        PASTE(AccessibilityNodeInfo.ACTION_PASTE, android.R.id.paste),
    }

    private val trackedModifiers = setOf(
        ControlKey.Control, ControlKey.RControl, ControlKey.Meta, ControlKey.RWin, ControlKey.Alt, ControlKey.RAlt,
        ControlKey.Shift, ControlKey.RShift
    )

    private fun isCommandActive(keyEvent: KeyEvent): Boolean =
        isModifierActive(keyEvent, ControlKey.Control, ControlKey.RControl, ControlKey.Meta, ControlKey.RWin)

    private fun isAltActive(keyEvent: KeyEvent): Boolean =
        isModifierActive(keyEvent, ControlKey.Alt, ControlKey.RAlt)

    private fun isShiftActive(keyEvent: KeyEvent): Boolean =
        isModifierActive(keyEvent, ControlKey.Shift, ControlKey.RShift)

    private val ctrlMeta = KeyEventAndroid.META_CTRL_ON or KeyEventAndroid.META_CTRL_LEFT_ON
    private val shiftMeta = KeyEventAndroid.META_SHIFT_ON or KeyEventAndroid.META_SHIFT_LEFT_ON

    private fun commandShortcutFor(keyEvent: KeyEvent, keyboardMode: KeyboardMode, isDown: Boolean): KeyEventAndroid? {
        if (!isCommandActive(keyEvent) || isAltActive(keyEvent) || !keyEvent.hasChr() || keyEvent.hasControlKey()) {
            return null
        }
        val chr = keyEvent.getChr()
        var meta = ctrlMeta
        if (isShiftActive(keyEvent)) {
            meta = meta or shiftMeta
        }
        val keyCode = if (keyboardMode == KeyboardMode.Legacy) {
            val c = if (chr in 1..26) 'a' + (chr - 1) else chr.toChar()
            if (c.isUpperCase()) {
                meta = meta or shiftMeta
            }
            keyCodeForChar(c.lowercaseChar())
        } else {
            chr
        }
        if (keyCode == 0) {
            return null
        }
        val now = SystemClock.uptimeMillis()
        val action = if (isDown) KeyEventAndroid.ACTION_DOWN else KeyEventAndroid.ACTION_UP
        return KeyEventAndroid(now, now, action, keyCode, 0, meta)
    }

    private fun keyCodeForChar(c: Char): Int {
        val events = KeyCharacterMap.load(KeyCharacterMap.VIRTUAL_KEYBOARD).getEvents(charArrayOf(c)) ?: return 0
        return events.firstOrNull { !KeyEventAndroid.isModifierKey(it.keyCode) }?.keyCode ?: 0
    }

    private fun sendCommandShortcut(event: KeyEventAndroid, isPress: Boolean) {
        if (Build.VERSION.SDK_INT < 33) {
            return
        }
        try {
            getInputMethod()?.getCurrentInputConnection()?.let { connection ->
                connection.sendKeyEvent(event)
                if (isPress) {
                    connection.sendKeyEvent(KeyEventAndroid.changeAction(event, KeyEventAndroid.ACTION_UP))
                }
            }
        } catch (e: Exception) {
            Log.e(logTag, "Command shortcut error: ${e.message}")
        }
    }

    private fun withHeldModifiers(keyEvent: KeyEvent, event: KeyEventAndroid): KeyEventAndroid {
        if (KeyEventAndroid.isModifierKey(event.keyCode)) {
            return event
        }
        var meta = event.metaState
        if (isCommandActive(keyEvent)) {
            meta = meta or ctrlMeta
        }
        if (isShiftActive(keyEvent)) {
            meta = meta or shiftMeta
        }
        return if (meta == event.metaState) {
            event
        } else {
            KeyEventAndroid(event.downTime, event.eventTime, event.action, event.keyCode, event.repeatCount, meta)
        }
    }
    private val heldModifierSince = HashMap<ControlKey, Long>()
    private val heldModifierMaxMs = 10_000L

    private fun trackHeldModifier(keyEvent: KeyEvent) {
        if (!keyEvent.hasControlKey() || keyEvent.getControlKey() !in trackedModifiers) {
            return
        }
        synchronized(heldModifierSince) {
            if (keyEvent.getDown()) {
                heldModifierSince[keyEvent.getControlKey()] = SystemClock.uptimeMillis()
            } else {
                heldModifierSince.remove(keyEvent.getControlKey())
            }
        }
    }

    private fun isHeld(key: ControlKey): Boolean {
        val since = synchronized(heldModifierSince) { heldModifierSince[key] } ?: return false
        return SystemClock.uptimeMillis() - since < heldModifierMaxMs
    }

    private fun isModifierActive(keyEvent: KeyEvent, vararg keys: ControlKey): Boolean {
        val modifiers = keyEvent.getModifiersList()
        return keys.any { modifiers.contains(it) || isHeld(it) }
    }

    private fun clipboardShortcutFor(keyEvent: KeyEvent, keyboardMode: KeyboardMode): ClipboardShortcut? {
        if (!isCommandActive(keyEvent) || isAltActive(keyEvent) || isShiftActive(keyEvent) || !keyEvent.hasChr()) {
            return null
        }
        val chr = keyEvent.getChr()
        val letter = if (keyboardMode == KeyboardMode.Legacy) {
            if (chr in 1..26) 'a' + (chr - 1) else chr.toChar().lowercaseChar()
        } else {
            when (chr) {
                KeyEventAndroid.KEYCODE_A -> 'a'
                KeyEventAndroid.KEYCODE_C -> 'c'
                KeyEventAndroid.KEYCODE_X -> 'x'
                KeyEventAndroid.KEYCODE_V -> 'v'
                else -> null
            }
        }
        return when (letter) {
            'a' -> ClipboardShortcut.SELECT_ALL
            'c' -> ClipboardShortcut.COPY
            'x' -> ClipboardShortcut.CUT
            'v' -> ClipboardShortcut.PASTE
            else -> null
        }
    }

    private fun performClipboardShortcut(shortcut: ClipboardShortcut) {
        val node = findFocus(AccessibilityNodeInfo.FOCUS_INPUT)
        var done = false
        if (node != null) {
            node.refresh()
            val copied = if (shortcut == ClipboardShortcut.COPY || shortcut == ClipboardShortcut.CUT) selectedText(node) else null
            done = if (shortcut == ClipboardShortcut.SELECT_ALL) {
                val arguments = Bundle()
                arguments.putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, 0)
                arguments.putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, visibleTextLength(node))
                node.performAction(shortcut.nodeAction, arguments)
            } else {
                node.performAction(shortcut.nodeAction)
            }
            if (done && copied != null) {
                MainActivity.rdClipboardManager?.sendHostText(copied)
            }
        }
        if (!done && Build.VERSION.SDK_INT >= 33) {
            try {
                getInputMethod()?.getCurrentInputConnection()?.let { connection ->
                    connection.performContextMenuAction(shortcut.menuId)
                    done = true
                }
            } catch (e: Exception) {
                Log.e(logTag, "Clipboard shortcut error: ${e.message}")
            }
        }
        Log.d(logTag, "Clipboard shortcut $shortcut done:$done")
    }

    private fun visibleTextLength(node: AccessibilityNodeInfo): Int {
        if (Build.VERSION.SDK_INT >= 26 && node.isShowingHintText()) {
            return 0
        }
        return node.getText()?.length ?: 0
    }

    private fun selectedText(node: AccessibilityNodeInfo): String? {
        if (node.isPassword()) {
            return null
        }
        val text = node.getText() ?: return null
        if (Build.VERSION.SDK_INT >= 26 && node.isShowingHintText()) {
            return null
        }
        val start = minOf(node.textSelectionStart, node.textSelectionEnd)
        val end = maxOf(node.textSelectionStart, node.textSelectionEnd)
        if (start < 0 || end > text.length || start == end) {
            return null
        }
        return text.subSequence(start, end).toString()
    }

    private fun numpadTextFor(keyEvent: KeyEvent): String? {
        if (!keyEvent.hasControlKey()) {
            return null
        }
        return when (keyEvent.getControlKey()) {
            ControlKey.Divide -> "/"
            ControlKey.Multiply -> "*"
            ControlKey.Subtract -> "-"
            ControlKey.Add -> "+"
            ControlKey.Decimal -> DecimalFormatSymbols.getInstance().decimalSeparator.toString()
            else -> numpadDigits[keyEvent.getControlKey()]
        }
    }

    private val numpadDigits = mapOf(
        ControlKey.Numpad0 to "0",
        ControlKey.Numpad1 to "1",
        ControlKey.Numpad2 to "2",
        ControlKey.Numpad3 to "3",
        ControlKey.Numpad4 to "4",
        ControlKey.Numpad5 to "5",
        ControlKey.Numpad6 to "6",
        ControlKey.Numpad7 to "7",
        ControlKey.Numpad8 to "8",
        ControlKey.Numpad9 to "9",
    )

    private fun tryHandleVolumeKeyEvent(event: KeyEventAndroid): Boolean {
        when (event.keyCode) {
            KeyEventAndroid.KEYCODE_VOLUME_UP -> {
                if (event.action == KeyEventAndroid.ACTION_DOWN) {
                    volumeController.raiseVolume(null, true, AudioManager.STREAM_SYSTEM)
                }
                return true
            }
            KeyEventAndroid.KEYCODE_VOLUME_DOWN -> {
                if (event.action == KeyEventAndroid.ACTION_DOWN) {
                    volumeController.lowerVolume(null, true, AudioManager.STREAM_SYSTEM)
                }
                return true
            }
            KeyEventAndroid.KEYCODE_VOLUME_MUTE -> {
                if (event.action == KeyEventAndroid.ACTION_DOWN) {
                    volumeController.toggleMute(true, AudioManager.STREAM_SYSTEM)
                }
                return true
            }
            else -> {
                return false
            }
        }
    }

    private fun tryHandlePowerKeyEvent(event: KeyEventAndroid): Boolean {
        if (event.keyCode == KeyEventAndroid.KEYCODE_POWER) {
            // Perform power dialog action when action is up
            if (event.action == KeyEventAndroid.ACTION_UP) {
                performGlobalAction(GLOBAL_ACTION_POWER_DIALOG);
            }
            return true
        }
        return false
    }

    private fun insertAccessibilityNode(list: LinkedList<AccessibilityNodeInfo>, node: AccessibilityNodeInfo) {
        if (node == null) {
            return
        }
        if (list.contains(node)) {
            return
        }
        list.add(node)
    }

    private fun findChildNode(node: AccessibilityNodeInfo?): AccessibilityNodeInfo? {
        if (node == null) {
            return null
        }
        if (node.isEditable() && node.isFocusable()) {
            return node
        }
        val childCount = node.getChildCount()
        for (i in 0 until childCount) {
            val child = node.getChild(i)
            if (child != null) {
                if (child.isEditable() && child.isFocusable()) {
                    return child
                }
                if (Build.VERSION.SDK_INT < 33) {
                    child.recycle()
                }
            }
        }
        for (i in 0 until childCount) {
            val child = node.getChild(i)
            if (child != null) {
                val result = findChildNode(child)
                if (Build.VERSION.SDK_INT < 33) {
                    if (child != result) {
                        child.recycle()
                    }
                }
                if (result != null) {
                    return result
                }
            }
        }
        return null
    }

    private fun possibleAccessibiltyNodes(): LinkedList<AccessibilityNodeInfo> {
        val linkedList = LinkedList<AccessibilityNodeInfo>()
        val latestList = LinkedList<AccessibilityNodeInfo>()

        val focusInput = findFocus(AccessibilityNodeInfo.FOCUS_INPUT)
        var focusAccessibilityInput = findFocus(AccessibilityNodeInfo.FOCUS_ACCESSIBILITY)

        val rootInActiveWindow = getRootInActiveWindow()


        if (focusInput != null) {
            if (focusInput.isFocusable() && focusInput.isEditable()) {
                insertAccessibilityNode(linkedList, focusInput)
            } else {
                insertAccessibilityNode(latestList, focusInput)
            }
        }

        if (focusAccessibilityInput != null) {
            if (focusAccessibilityInput.isFocusable() && focusAccessibilityInput.isEditable()) {
                insertAccessibilityNode(linkedList, focusAccessibilityInput)
            } else {
                insertAccessibilityNode(latestList, focusAccessibilityInput)
            }
        }

        val childFromFocusInput = findChildNode(focusInput)

        if (childFromFocusInput != null) {
            insertAccessibilityNode(linkedList, childFromFocusInput)
        }

        val childFromFocusAccessibilityInput = findChildNode(focusAccessibilityInput)
        if (childFromFocusAccessibilityInput != null) {
            insertAccessibilityNode(linkedList, childFromFocusAccessibilityInput)
        }

        if (rootInActiveWindow != null) {
            insertAccessibilityNode(linkedList, rootInActiveWindow)
        }

        for (item in latestList) {
            insertAccessibilityNode(linkedList, item)
        }

        return linkedList
    }

    private fun trySendKeyEvent(event: KeyEventAndroid, node: AccessibilityNodeInfo, textToCommit: String?): Boolean {
        node.refresh()
        this.fakeEditTextForTextStateCalculation?.setSelection(0,0)
        this.fakeEditTextForTextStateCalculation?.setText(null)

        val text = node.getText()
        var isShowingHint = false
        if (Build.VERSION.SDK_INT >= 26) {
            isShowingHint = node.isShowingHintText()
        }

        var textSelectionStart = node.textSelectionStart
        var textSelectionEnd = node.textSelectionEnd

        if (text != null) {
            if (textSelectionStart > text.length) {
                textSelectionStart = text.length
            }
            if (textSelectionEnd > text.length) {
                textSelectionEnd = text.length
            }
            if (textSelectionStart > textSelectionEnd) {
                textSelectionStart = textSelectionEnd
            }
        }

        var success = false


        if (textToCommit != null) {
            if ((textSelectionStart == -1) || (textSelectionEnd == -1)) {
                val newText = textToCommit
                this.fakeEditTextForTextStateCalculation?.setText(newText)
                success = updateTextForAccessibilityNode(node)
            } else if (text != null) {
                this.fakeEditTextForTextStateCalculation?.setText(text)
                this.fakeEditTextForTextStateCalculation?.setSelection(
                    textSelectionStart,
                    textSelectionEnd
                )
                this.fakeEditTextForTextStateCalculation?.text?.insert(textSelectionStart, textToCommit)
                success = updateTextAndSelectionForAccessibiltyNode(node)
            }
        } else {
            if (isShowingHint) {
                this.fakeEditTextForTextStateCalculation?.setText(null)
            } else {
                this.fakeEditTextForTextStateCalculation?.setText(text)
            }
            if (textSelectionStart != -1 && textSelectionEnd != -1) {
                Log.d(logTag, "setting selection $textSelectionStart $textSelectionEnd")
                this.fakeEditTextForTextStateCalculation?.setSelection(
                    textSelectionStart,
                    textSelectionEnd
                )
            }

            this.fakeEditTextForTextStateCalculation?.let {
                // This is essiential to make sure layout object is created. OnKeyDown may not work if layout is not created.
                val rect = Rect()
                node.getBoundsInScreen(rect)

                it.layout(rect.left, rect.top, rect.right, rect.bottom)
                it.onPreDraw()
                if (event.action == KeyEventAndroid.ACTION_DOWN) {
                    val succ = it.onKeyDown(event.getKeyCode(), event)
                    Log.d(logTag, "onKeyDown $succ")
                } else if (event.action == KeyEventAndroid.ACTION_UP) {
                    val success = it.onKeyUp(event.getKeyCode(), event)
                    Log.d(logTag, "keyup $success")
                } else {}
            }

            success = updateTextAndSelectionForAccessibiltyNode(node)
        }
        return success
    }

    fun updateTextForAccessibilityNode(node: AccessibilityNodeInfo): Boolean {
        var success = false
        this.fakeEditTextForTextStateCalculation?.text?.let {
            val arguments = Bundle()
            arguments.putCharSequence(
                AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE,
                it.toString()
            )
            success = node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, arguments)
        }
        return success
    }

    fun updateTextAndSelectionForAccessibiltyNode(node: AccessibilityNodeInfo): Boolean {
        var success = updateTextForAccessibilityNode(node)

        if (success) {
            val selectionStart = this.fakeEditTextForTextStateCalculation?.selectionStart
            val selectionEnd = this.fakeEditTextForTextStateCalculation?.selectionEnd

            if (selectionStart != null && selectionEnd != null) {
                val arguments = Bundle()
                arguments.putInt(
                    AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT,
                    selectionStart
                )
                arguments.putInt(
                    AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT,
                    selectionEnd
                )
                success = node.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION, arguments)
                Log.d(logTag, "Update selection to $selectionStart $selectionEnd success:$success")
            }
        }

        return success
    }


    override fun onAccessibilityEvent(event: AccessibilityEvent) {
    }

    override fun onServiceConnected() {
        super.onServiceConnected()
        ctx = this
        notifyRemoteInputState()
        StaleImeInvalidateGuard.installIfAffected()
        val info = AccessibilityServiceInfo()
        if (Build.VERSION.SDK_INT >= 33) {
            info.flags = FLAG_INPUT_METHOD_EDITOR or FLAG_RETRIEVE_INTERACTIVE_WINDOWS
        } else {
            info.flags = FLAG_RETRIEVE_INTERACTIVE_WINDOWS
        }
        setServiceInfo(info)
        fakeEditTextForTextStateCalculation = EditText(this)
        // Size here doesn't matter, we won't show this view.
        fakeEditTextForTextStateCalculation?.layoutParams = LayoutParams(100, 100)
        fakeEditTextForTextStateCalculation?.onPreDraw()
        val layout = fakeEditTextForTextStateCalculation?.getLayout()
        Log.d(logTag, "fakeEditTextForTextStateCalculation layout:$layout")
        Log.d(logTag, "onServiceConnected!")
    }

    override fun onDestroy() {
        ctx = null
        notifyRemoteInputState()
        super.onDestroy()
    }

    override fun onUnbind(intent: Intent?): Boolean {
        ctx = null
        notifyRemoteInputState()
        return super.onUnbind(intent)
    }

    override fun onInterrupt() {}
}
