plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.plugin.compose")
}

android {
    namespace = "org.ts6mobile.app"
    compileSdk = 37

    defaultConfig {
        applicationId = "org.ts6mobile.preview"
        minSdk = 26
        targetSdk = 37
        versionCode = 1
        versionName = "0.1-preview"
    }

    buildFeatures { compose = true }
}

// Enable production packaging only once the real session adapter is wired.
androidComponents {
    beforeVariants(selector().withBuildType("release")) { it.enable = false }
}

dependencies {
    debugImplementation(project(":feature"))
    debugImplementation(platform("androidx.compose:compose-bom:2026.09.00"))
    debugImplementation("androidx.activity:activity-compose:1.13.0")
    debugImplementation("androidx.compose.ui:ui")
    testImplementation("junit:junit:4.13.2")
}
