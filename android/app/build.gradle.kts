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
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }

    buildFeatures { compose = true }
}

// Enable production packaging only once the real session adapter is wired.
androidComponents {
    beforeVariants(selector().withBuildType("release")) { it.enable = false }
}

dependencies {
    val bom = platform("androidx.compose:compose-bom:2026.09.00")
    debugImplementation(project(":feature"))
    debugImplementation(bom)
    debugImplementation("androidx.activity:activity-compose:1.13.0")
    debugImplementation("androidx.compose.ui:ui")
    debugImplementation("androidx.compose.ui:ui-test-manifest")
    testImplementation("junit:junit:4.13.2")
    androidTestImplementation(bom)
    androidTestImplementation("androidx.test.ext:junit:1.3.0")
    androidTestImplementation("androidx.test:runner:1.7.0")
    androidTestImplementation("androidx.test.espresso:espresso-core:3.8.0-alpha04")
    androidTestImplementation("androidx.compose.ui:ui-test-junit4")
}
