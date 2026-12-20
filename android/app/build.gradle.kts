import com.android.build.api.variant.HostTestBuilder
import java.nio.file.Files
import java.nio.file.Path
import java.io.OutputStream
import java.security.DigestInputStream
import java.security.MessageDigest
import java.util.HexFormat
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

val retainedProperties = gradle.startParameter.projectProperties
val retainedArm64Sha256 = retainedProperties["retainedArm64Sha256"]
val retainedX86_64Sha256 = retainedProperties["retainedX86_64Sha256"]
val retainedPropertyCount = listOf(retainedProperties["retainedBinding"], retainedArm64Sha256, retainedX86_64Sha256)
    .count { it != null }
require(retainedPropertyCount == 0 || retainedPropertyCount == 3) {
    "Use -PretainedBinding, -PretainedArm64Sha256 and -PretainedX86_64Sha256 together"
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
    val arm64Digest = retainedDigest("retainedArm64Sha256", retainedArm64Sha256)
    val x86_64Digest = retainedDigest("retainedX86_64Sha256", retainedX86_64Sha256)
    val audit = rootDir.toPath().toRealPath().parent.resolve(".audit")
    val stage = audit.resolve(selection)
    StageRetainedBinding.requireSourceLayout(stage)

    val stageSources = tasks.register<StageRetainedBinding>("stageRetainedBinding")
    val jna = files(stageSources.flatMap { it.jnaOutput.file("jna.aar") }).builtBy(stageSources)
    stageSources.configure {
        bindingDirectory.set(stage.toFile())
        arm64Sha256.set(arm64Digest)
        x86_64Sha256.set(x86_64Digest)
        jnaOutput.set(layout.buildDirectory.dir("generated/retainedBinding/jna"))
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

fun retainedDigest(property: String, value: String?): String {
    require(value != null && value.matches(Regex("[0-9a-fA-F]{64}"))) {
        "Use -P$property with exactly 64 hexadecimal characters"
    }
    return value.lowercase()
}

abstract class StageRetainedBinding @Inject constructor(private val fileSystem: FileSystemOperations) : DefaultTask() {
    @get:InputDirectory abstract val bindingDirectory: DirectoryProperty
    @get:Input abstract val arm64Sha256: Property<String>
    @get:Input abstract val x86_64Sha256: Property<String>
    @get:OutputDirectory abstract val kotlinOutput: DirectoryProperty
    @get:OutputDirectory abstract val jniOutput: DirectoryProperty
    @get:OutputDirectory abstract val jnaOutput: DirectoryProperty

    init {
        doNotTrackState("Verify retained binding inputs and staged outputs on every execution")
    }

    @TaskAction
    fun stage() {
        val source = bindingDirectory.get().asFile.toPath()
        requireSourceLayout(source)
        // Keep the Kotlin and JNA digests in sync with generate_lab.py and verify.py, respectively.
        stageFiles(source, kotlinOutput, mapOf(
            "windows_compat.kt" to "b9b850ae73c967ae9d4268129e9d9d88e018ffd795fd4e6e8a3b163750860011",
        ))
        stageFiles(source, jniOutput, mapOf(
            "arm64-v8a/libwindows_compat.so" to arm64Sha256.get(),
            "x86_64/libwindows_compat.so" to x86_64Sha256.get(),
        ))
        stageFiles(source, jnaOutput, mapOf(
            "jna.aar" to "4dbeffffa665d97ad5aa7eee297531d3c841a86716ab7f774fd6956422b3cf38",
        ))
    }

    private fun stageFiles(source: Path, output: DirectoryProperty, digests: Map<String, String>) {
        digests.forEach { (name, expected) -> requireDigest(source.resolve(name), expected) }
        fileSystem.sync {
            from(source.toFile()) { include(digests.keys) }
            into(output)
        }
        val destination = output.get().asFile.toPath()
        digests.forEach { (name, expected) -> requireDigest(destination.resolve(name), expected) }
    }

    private fun requireDigest(path: Path, expected: String) {
        requireLocalFile(path)
        val digest = MessageDigest.getInstance("SHA-256")
        DigestInputStream(Files.newInputStream(path), digest).use { stream ->
            stream.copyTo(OutputStream.nullOutputStream())
        }
        require(HexFormat.of().formatHex(digest.digest()) == expected) { "Unexpected retained binding SHA-256 for $path" }
    }

    companion object {
        fun requireSourceLayout(stage: Path) {
            val audit = stage.parent
            require(Files.isDirectory(audit) && audit.toRealPath() == audit) { "Expected repository .audit directory" }
            val abis = listOf("arm64-v8a", "x86_64")
            requireExactDirectory(stage, setOf("windows_compat.kt", "jna.aar") + abis)
            abis.forEach { abi ->
                requireExactDirectory(stage.resolve(abi), setOf("libwindows_compat.so"))
                requireLocalFile(stage.resolve("$abi/libwindows_compat.so"))
            }
            requireLocalFile(stage.resolve("windows_compat.kt"))
            requireLocalFile(stage.resolve("jna.aar"))
        }

        private fun requireExactDirectory(path: Path, entries: Set<String>) {
            require(Files.isDirectory(path) && path.toRealPath() == path && path.toFile().list()?.toSet() == entries) {
                "Unexpected retained binding directory layout"
            }
        }

        private fun requireLocalFile(path: Path) {
            require(Files.isRegularFile(path) && path.toRealPath() == path) { "Expected a local retained binding file" }
        }
    }
}
