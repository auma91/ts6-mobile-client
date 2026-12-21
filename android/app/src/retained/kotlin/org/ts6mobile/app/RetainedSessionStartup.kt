package org.ts6mobile.app

import android.app.Application
import android.os.Looper
import androidx.annotation.MainThread

internal object RetainedSessionStartup {
    private var installed = false

    /**
     * Install once from trusted application startup, before launching MainActivity.
     * The supplier runs on the admission worker after a Connect muted action. Each call transfers
     * a fresh owned record that the adapter wipes, or returns null when no input is available.
     * Close the returned registration on the main thread to detach it from future activities.
     */
    @MainThread
    fun install(application: Application, freshOwnedRecord: () -> ByteArray?): AutoCloseable =
        install(application, RetainedAdmission(freshOwnedRecord))

    @MainThread
    internal fun install(application: Application, adapter: RetainedAdmission): AutoCloseable {
        check(Looper.myLooper() === Looper.getMainLooper()) { "Install the retained session port on the main thread" }
        // Existing activities can still hold the port after the registration closes.
        check(!installed) { "The retained session port can only be installed once per process" }
        val registration = MainActivity.installNativeSessionPort(application, adapter.port)
        installed = true
        return registration
    }
}
