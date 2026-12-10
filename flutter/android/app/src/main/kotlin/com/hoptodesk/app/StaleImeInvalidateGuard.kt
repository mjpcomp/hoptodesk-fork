package com.hoptodesk.app

import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log

object StaleImeInvalidateGuard {
    private const val logTag = "ime guard"
    private var installed = false

    fun installIfAffected() {
        if (Build.VERSION.SDK_INT == 33) {
            install()
        }
    }

    fun install() {
        if (installed) {
            return
        }
        installed = true
        Handler(Looper.getMainLooper()).post { loopSkippingStaleInvalidate() }
    }

    fun isStaleInvalidateInput(e: Throwable): Boolean {
        val top = e.stackTrace.firstOrNull() ?: return false
        return e is NullPointerException &&
            top.className == "android.accessibilityservice.InputMethod\$SessionImpl" &&
            top.methodName == "invalidateInput"
    }

    private fun loopSkippingStaleInvalidate() {
        while (true) {
            try {
                Looper.loop()
            } catch (e: NullPointerException) {
                if (!isStaleInvalidateInput(e)) {
                    throw e
                }
                Log.w(logTag, "Skipped stale accessibility invalidateInput")
            }
        }
    }
}
