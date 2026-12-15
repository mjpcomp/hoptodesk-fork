package com.hoptodesk.app

import android.Manifest.permission.*
import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.content.RestrictionsManager
import android.content.pm.PackageManager
import android.media.AudioRecord
import android.media.AudioRecord.READ_BLOCKING
import android.media.MediaCodecList
import android.media.MediaFormat
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.provider.Settings
import android.provider.Settings.*
import android.util.DisplayMetrics
import android.util.Log
import android.view.WindowManager
import android.widget.Toast
import androidx.annotation.RequiresApi
import androidx.core.content.ContextCompat.getSystemService
import com.hjq.permissions.Permission
import com.hjq.permissions.XXPermissions
import ffi.FFI
import java.nio.ByteBuffer
import java.util.*


// intent action, extra
val isRemoteInputAvailable: Boolean
    get() = InputService.isOpen || ZebraInput.isAvailable || SystemInput.isAvailable

fun syncRemoteInputAvailable() {
    FFI.setRemoteInputAvailable(isRemoteInputAvailable)
}

fun notifyRemoteInputState() {
    syncRemoteInputAvailable()
    val inputState = isRemoteInputAvailable.toString()
    Handler(Looper.getMainLooper()).post {
        MainActivity.flutterMethodChannel?.invokeMethod(
            "on_state_changed",
            mapOf("name" to "input", "value" to inputState)
        )
    }
}

fun stopInputService() {
    val inputService = InputService.ctx
    if (inputService != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
        inputService.disableSelf()
    } else {
        InputService.ctx = null
        MainActivity.flutterMethodChannel?.invokeMethod(
            "on_state_changed",
            mapOf("name" to "input", "value" to isRemoteInputAvailable.toString())
        )
    }
}

fun stopInputServiceAfterSession() {
    if (InputService.ctx == null || Build.VERSION.SDK_INT < Build.VERSION_CODES.N) return
    Handler(Looper.getMainLooper()).post { stopInputService() }
}

const val ACT_REQUEST_MEDIA_PROJECTION = "REQUEST_MEDIA_PROJECTION"
const val ACT_INIT_MEDIA_PROJECTION_AND_SERVICE = "INIT_MEDIA_PROJECTION_AND_SERVICE"
const val ACT_LOGIN_REQ_NOTIFY = "LOGIN_REQ_NOTIFY"
const val EXT_INIT_FROM_BOOT = "EXT_INIT_FROM_BOOT"
const val EXT_MEDIA_PROJECTION_RES_INTENT = "MEDIA_PROJECTION_RES_INTENT"
const val EXT_LOGIN_REQ_NOTIFY = "LOGIN_REQ_NOTIFY"

// Activity requestCode
const val REQ_INVOKE_PERMISSION_ACTIVITY_MEDIA_PROJECTION = 101
const val REQ_REQUEST_MEDIA_PROJECTION = 201

// Activity responseCode
const val RES_FAILED = -100

// Flutter channel
const val START_ACTION = "start_action"
const val GET_START_ON_BOOT_OPT = "get_start_on_boot_opt"
const val SET_START_ON_BOOT_OPT = "set_start_on_boot_opt"
const val GET_START_ON_BOOT_MANAGED = "get_start_on_boot_managed"
const val SYNC_APP_DIR_CONFIG_PATH = "sync_app_dir"
const val GET_VALUE = "get_value"

const val KEY_IS_SUPPORT_VOICE_CALL = "KEY_IS_SUPPORT_VOICE_CALL"

const val KEY_SHARED_PREFERENCES = "KEY_SHARED_PREFERENCES"
const val KEY_START_ON_BOOT_OPT = "KEY_START_ON_BOOT_OPT"
const val KEY_DASHBOARD_LINKED = "KEY_DASHBOARD_LINKED"
const val KEY_APP_DIR_CONFIG_PATH = "KEY_APP_DIR_CONFIG_PATH"
const val KEY_DEVICE_FINGERPRINT = "KEY_DEVICE_FINGERPRINT"

@SuppressLint("ConstantLocale")
val LOCAL_NAME = Locale.getDefault().toString()
val SCREEN_INFO = Info(0, 0, 1, 200)

data class Info(
    var width: Int, var height: Int, var scale: Int, var dpi: Int
)

fun clearPasswordIfRestoredToNewDevice(context: Context) {
    val androidId = Secure.getString(context.contentResolver, Secure.ANDROID_ID)
    if (androidId.isNullOrEmpty()) return
    val prefs = context.getSharedPreferences(KEY_SHARED_PREFERENCES, Context.MODE_PRIVATE)
    val stored = prefs.getString(KEY_DEVICE_FINGERPRINT, "") ?: ""
    if (stored == androidId) return
    if (stored.isNotEmpty()) {
        val configPath = prefs.getString(KEY_APP_DIR_CONFIG_PATH, "") ?: ""
        if (configPath.isEmpty()) return
        Log.w("common", "config restored from a different device, clearing permanent password")
        FFI.clearPermanentPassword(configPath)
    }
    prefs.edit().putString(KEY_DEVICE_FINGERPRINT, androidId).apply()
}

private fun managedConfig(context: Context): Bundle? = try {
    (context.getSystemService(Context.RESTRICTIONS_SERVICE) as? RestrictionsManager)
        ?.applicationRestrictions
} catch (e: Throwable) {
    Log.e("common", "managed config read failed: ${e.message}")
    null
}

fun managedEnrollmentToken(context: Context): String? =
    managedConfig(context)?.getString("enrollment_token")?.trim()?.takeIf { it.isNotEmpty() }

fun managedDeviceName(context: Context): String? =
    managedConfig(context)?.getString("device_name")?.trim()?.takeIf { it.isNotEmpty() }

fun managedKeepScreenOn(context: Context): String =
    managedConfig(context)?.getString("keep_screen_on")?.trim() ?: ""

fun managedStartOnBoot(context: Context): Boolean =
    when (val value = managedConfig(context)?.get("start_on_boot")) {
        is Boolean -> value
        is String -> value.trim().lowercase() in setOf("true", "1")
        else -> false
    }

fun startOnBootEnabled(context: Context): Boolean =
    context.getSharedPreferences(KEY_SHARED_PREFERENCES, Context.MODE_PRIVATE)
        .getBoolean(KEY_START_ON_BOOT_OPT, false) || managedStartOnBoot(context)

fun startScreenSharingInBackground(context: Context) {
    if (!XXPermissions.isGranted(context, REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, SYSTEM_ALERT_WINDOW)) {
        Log.d("common", "REQUEST_IGNORE_BATTERY_OPTIMIZATIONS or SYSTEM_ALERT_WINDOW is not granted")
        return
    }
    val intent = Intent(context, MainService::class.java).apply {
        action = ACT_INIT_MEDIA_PROJECTION_AND_SERVICE
        putExtra(EXT_INIT_FROM_BOOT, true)
    }
    try {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            context.startForegroundService(intent)
        } else {
            context.startService(intent)
        }
        Toast.makeText(context, "${context.getString(R.string.app_name)} is Open", Toast.LENGTH_LONG).show()
    } catch (e: Exception) {
        Log.e("common", "screen sharing start failed: $e")
    }
}

fun isSupportVoiceCall(): Boolean {
    // https://developer.android.com/reference/android/media/MediaRecorder.AudioSource#VOICE_COMMUNICATION
    return Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
}

fun requestPermission(context: Context, type: String) {
    XXPermissions.with(context)
        .permission(type)
        .request { _, all ->
            if (all) {
                Handler(Looper.getMainLooper()).post {
                    MainActivity.flutterMethodChannel?.invokeMethod(
                        "on_android_permission_result",
                        mapOf("type" to type, "result" to all)
                    )
                }
            }
        }
}

fun startAction(context: Context, action: String): Boolean {
    try {
        context.startActivity(Intent(action).apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP)
            // don't pass package name when launch ACTION_ACCESSIBILITY_SETTINGS
            if (ACTION_ACCESSIBILITY_SETTINGS != action) {
                data = Uri.parse("package:" + context.packageName)
            }
        })
        return true
    } catch (e: Exception) {
        e.printStackTrace()
        return false
    }
}

fun canOpenAllFilesAccessSettings(context: Context): Boolean {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
        return true
    }
    val intents = listOf(
        Intent(
            Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION,
            Uri.parse("package:" + context.packageName)
        ),
        Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION)
    )
    return intents.any { intent ->
        context.packageManager.queryIntentActivities(intent, PackageManager.MATCH_DEFAULT_ONLY)
            .any {
                val required = it.activityInfo.permission
                required == null ||
                    context.checkSelfPermission(required) == PackageManager.PERMISSION_GRANTED
            }
    }
}

class AudioReader(val bufSize: Int, private val maxFrames: Int) {
    private var currentPos = 0
    private val bufferPool: Array<ByteBuffer>

    init {
        if (maxFrames < 0 || maxFrames > 32) {
            throw Exception("Out of bounds")
        }
        if (bufSize <= 0) {
            throw Exception("Wrong bufSize")
        }
        bufferPool = Array(maxFrames) {
            ByteBuffer.allocateDirect(bufSize)
        }
    }

    private fun next() {
        currentPos++
        if (currentPos >= maxFrames) {
            currentPos = 0
        }
    }

    @RequiresApi(Build.VERSION_CODES.M)
    fun readSync(audioRecord: AudioRecord): ByteBuffer? {
        val buffer = bufferPool[currentPos]
        val res = audioRecord.read(buffer, bufSize, READ_BLOCKING)
        return if (res > 0) {
            next()
            buffer
        } else {
            null
        }
    }
}


fun getScreenSize(windowManager: WindowManager) : Pair<Int, Int>{
    var w = 0
    var h = 0
    @Suppress("DEPRECATION")
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        val m = windowManager.maximumWindowMetrics
        w = m.bounds.width()
        h = m.bounds.height()
    } else {
        val dm = DisplayMetrics()
        windowManager.defaultDisplay.getRealMetrics(dm)
        w = dm.widthPixels
        h = dm.heightPixels
    }
    return Pair(w, h)
}

 fun translate(input: String): String {
    Log.d("common", "translate:$LOCAL_NAME")
    return FFI.translateLocale(LOCAL_NAME, input)
}