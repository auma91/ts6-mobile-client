package org.ts6mobile.app

import android.app.Activity
import android.app.Application
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.annotation.MainThread
import org.ts6mobile.feature.ClientApp

class MainActivity : ComponentActivity() {
    private var nativeSessionPort: NativeSessionPort? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        val port = nativeSessionPort
        setContent {
            if (port == null) ClientApp() else DebugChatClient(port)
        }
    }

    private class NativeSessionRegistration(
        private val port: NativeSessionPort,
    ) : Application.ActivityLifecycleCallbacks {
        override fun onActivityCreated(activity: Activity, savedInstanceState: Bundle?) {
            // Android dispatches this during super.onCreate, before the activity selects its content.
            if (activity is MainActivity) {
                check(activity.nativeSessionPort == null) { "Configure only one native session port" }
                activity.nativeSessionPort = port
            }
        }

        override fun onActivityStarted(activity: Activity) = Unit
        override fun onActivityResumed(activity: Activity) = Unit
        override fun onActivityPaused(activity: Activity) = Unit
        override fun onActivityStopped(activity: Activity) = Unit
        override fun onActivitySaveInstanceState(activity: Activity, outState: Bundle) = Unit
        override fun onActivityDestroyed(activity: Activity) = Unit
    }

    companion object {
        /**
         * Register the application-owned port once at startup before launching this activity.
         * Closing the registration removes it for future activity instances.
         */
        @MainThread
        internal fun installNativeSessionPort(
            application: Application,
            port: NativeSessionPort,
        ): AutoCloseable {
            val registration = NativeSessionRegistration(port)
            application.registerActivityLifecycleCallbacks(registration)
            return AutoCloseable { application.unregisterActivityLifecycleCallbacks(registration) }
        }
    }
}
