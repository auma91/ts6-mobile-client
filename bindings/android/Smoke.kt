package org.ts6mobile.probe

import android.app.Activity
import android.app.Instrumentation
import android.os.Bundle
import android.os.Process
import android.os.SystemClock

class Smoke : Instrumentation() {
    override fun onCreate(arguments: Bundle?) {
        super.onCreate(arguments)
        start()
    }

    override fun onStart() {
        val started = SystemClock.elapsedRealtime()
        val result = Bundle()
        val passed = runCatching { uniffi.ts6_probe.main() }.isSuccess
        result.putString("fixture", if (passed) "passed" else "failed")
        result.putBoolean("process64", Process.is64Bit())
        result.putLong("elapsed_ms", SystemClock.elapsedRealtime() - started)
        finish(if (passed) Activity.RESULT_OK else Activity.RESULT_CANCELED, result)
    }
}
