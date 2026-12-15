plugins { id("com.android.application") }

android {
    namespace = "org.ts6mobile.probe"
    compileSdk = 37
    defaultConfig {
        applicationId = "org.ts6mobile.probe"
        minSdk = 26
        targetSdk = 37
        ndk { abiFilters += listOf("arm64-v8a", "x86_64") }
    }
}

androidComponents {
    beforeVariants(selector().withBuildType("release")) { it.enable = false }
}

dependencies {
    debugImplementation(files("jna.aar"))
    debugImplementation("org.jetbrains.kotlinx:kotlinx-coroutines-core:1.9.0")
}
