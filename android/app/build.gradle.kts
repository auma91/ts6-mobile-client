import com.android.build.api.variant.HostTestBuilder
import java.nio.file.Files
import java.nio.file.Path
import java.security.MessageDigest
import javax.inject.Inject
import org.gradle.api.file.FileSystemOperations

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

gradle.startParameter.projectProperties["retainedBinding"]?.let { selection ->
    require(selection.matches(Regex("retained-binding-[A-Za-z0-9][A-Za-z0-9_-]*"))) {
        "Use -PretainedBinding=retained-binding-<unique>"
    }
    val audit = rootDir.toPath().toRealPath().parent.resolve(".audit")
    require(Files.isDirectory(audit) && audit.toRealPath() == audit) { "Expected repository .audit directory" }
    val stage = audit.resolve(selection)
    val abis = listOf("arm64-v8a", "x86_64")
    requireExactDirectory(stage, setOf("windows_compat.kt", "jna.aar") + abis)
    abis.forEach { requireExactDirectory(stage.resolve(it), setOf("libwindows_compat.so")) }
    val libraryPaths = abis.map { "$it/libwindows_compat.so" }
    libraryPaths.forEach { requireLocalFile(stage.resolve(it)) }

    val source = requireLocalFile(stage.resolve("windows_compat.kt"))
    val jna = requireLocalFile(stage.resolve("jna.aar"))
    val kotlin = source.readText()
    require("RetainedAttemptInterface" in kotlin && "openPairedChat" !in kotlin) {
        "Expected Kotlin generated with retained-ffi alone"
    }
    val jnaSha = MessageDigest.getInstance("SHA-256").digest(jna.readBytes()).joinToString("") { "%02x".format(it) }
    // Keep in sync with bindings/android/verify.py.
    require(jnaSha == "4dbeffffa665d97ad5aa7eee297531d3c841a86716ab7f774fd6956422b3cf38") {
        "Unexpected JNA 5.17.0 AAR"
    }

    val stageSources = tasks.register<StageRetainedBinding>("stageRetainedBinding") {
        bindingSource.set(source)
        nativeLibraries.from(fileTree(stage.toFile()) { include(libraryPaths) })
        kotlinOutput.set(layout.buildDirectory.dir("generated/retainedBinding/kotlin"))
        jniOutput.set(layout.buildDirectory.dir("generated/retainedBinding/jniLibs"))
    }
    android.buildTypes.named("debug") { ndk { abiFilters += listOf("arm64-v8a", "x86_64") } }
    dependencies { debugImplementation(files(jna)) }
    androidComponents.onVariants(androidComponents.selector().withBuildType("debug")) { variant ->
        checkNotNull(variant.sources.kotlin).apply {
            addStaticSourceDirectory("src/retained/kotlin")
            addGeneratedSourceDirectory(stageSources, StageRetainedBinding::kotlinOutput)
        }
        checkNotNull(variant.sources.jniLibs).addGeneratedSourceDirectory(stageSources, StageRetainedBinding::jniOutput)
        val unitTest = checkNotNull(variant.hostTests[HostTestBuilder.UNIT_TEST_TYPE])
        checkNotNull(unitTest.sources.kotlin).addStaticSourceDirectory("src/testRetained/kotlin")
    }
}

fun requireExactDirectory(path: Path, entries: Set<String>) {
    require(Files.isDirectory(path) && path.toRealPath() == path && path.toFile().list()?.toSet() == entries) {
        "Unexpected retained binding directory layout"
    }
}

fun requireLocalFile(path: Path) = path.toFile().also {
    require(Files.isRegularFile(path) && path.toRealPath() == path) { "Expected a local retained binding file" }
}

abstract class StageRetainedBinding @Inject constructor(private val fileSystem: FileSystemOperations) : DefaultTask() {
    @get:InputFile abstract val bindingSource: RegularFileProperty
    @get:InputFiles abstract val nativeLibraries: ConfigurableFileCollection
    @get:OutputDirectory abstract val kotlinOutput: DirectoryProperty
    @get:OutputDirectory abstract val jniOutput: DirectoryProperty

    @TaskAction
    fun stage() {
        fileSystem.sync {
            from(bindingSource)
            into(kotlinOutput)
        }
        fileSystem.sync {
            from(nativeLibraries)
            into(jniOutput)
        }
    }
}
