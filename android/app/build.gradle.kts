import com.android.build.api.variant.DeviceTestBuilder
import com.android.build.api.variant.HostTestBuilder
import java.nio.file.Files
import java.nio.file.Path
import java.io.ByteArrayOutputStream
import java.io.OutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.file.LinkOption
import java.nio.file.NoSuchFileException
import java.nio.file.attribute.BasicFileAttributes
import java.security.DigestInputStream
import java.security.MessageDigest
import java.util.HexFormat
import javax.inject.Inject
import org.gradle.api.file.FileSystemOperations
import org.gradle.process.ExecOperations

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

val commandLineProperties = gradle.startParameter.projectProperties
val retainedBinding = commandLineProperties["retainedBinding"]
val retainedArm64Sha256 = commandLineProperties["retainedArm64Sha256"]
val retainedX86_64Sha256 = commandLineProperties["retainedX86_64Sha256"]
val interactiveBinding = commandLineProperties["interactiveBinding"]
val interactiveX86_64Sha256 = commandLineProperties["interactiveX86_64Sha256"]
val retainedPropertyCount = listOf(retainedBinding, retainedArm64Sha256, retainedX86_64Sha256)
    .count { it != null }
require(retainedPropertyCount == 0 || retainedPropertyCount == 3) {
    "Use -PretainedBinding, -PretainedArm64Sha256 and -PretainedX86_64Sha256 together"
}
require((interactiveBinding == null) == (interactiveX86_64Sha256 == null)) {
    "Use -PinteractiveBinding and -PinteractiveX86_64Sha256 together"
}
require(interactiveBinding == null || retainedPropertyCount == 0) {
    "Use interactive binding properties separately from retained binding properties"
}
require("interactiveArm64Sha256" !in commandLineProperties && "interactiveLab" !in commandLineProperties) {
    "Interactive bindings support only x86_64 staging and do not accept -PinteractiveArm64Sha256 or -PinteractiveLab"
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

val retainedLab = commandLineProperties["retainedLab"]?.let {
    require(it == "true" && retainedBinding != null) {
        "Use -PretainedLab=true only with -PretainedBinding=retained-binding-<unique>"
    }
    true
} ?: false

val selectedBinding = interactiveBinding ?: retainedBinding
selectedBinding?.let { selection ->
    val interactive = interactiveBinding != null
    val bindingType = if (interactive) "interactive" else "retained"
    val bindingPrefix = if (interactive) "interactive-chat-binding" else "retained-binding"
    require(selection.matches(Regex("$bindingPrefix-[A-Za-z0-9][A-Za-z0-9_-]*"))) {
        "Use -P${bindingType}Binding=$bindingPrefix-<unique>"
    }
    val arm64Digest = if (interactive) null else bindingDigest("retainedArm64Sha256", retainedArm64Sha256)
    val x86_64Digest = bindingDigest(
        "${bindingType}X86_64Sha256",
        if (interactive) interactiveX86_64Sha256 else retainedX86_64Sha256,
    )
    val audit = rootDir.toPath().toRealPath().parent.resolve(".audit")
    val stage = audit.resolve(selection)
    val abis = StageRetainedBinding.bindingAbis(interactive)
    StageRetainedBinding.requireSourceLayout(stage, abis)
    val outputRoot = layout.buildDirectory.dir("generated/${bindingType}Binding")
    StageRetainedBinding.requireSafeOutputTrees(
        listOf("kotlin", "jniLibs", "jna").map { outputRoot.get().dir(it).asFile.toPath() },
    )

    val stageSources = tasks.register<StageRetainedBinding>(
        if (interactive) "stageInteractiveBinding" else "stageRetainedBinding",
    )
    val jna = files(stageSources.flatMap { it.jnaOutput.file("jna.aar") }).builtBy(stageSources)
    stageSources.configure {
        bindingDirectory.set(stage.toFile())
        interactiveAbi.set(interactive)
        if (interactive) {
            require(System.getProperty("os.name").startsWith("Windows", ignoreCase = true)) {
                "Use the Windows Android build host for interactive binding staging"
            }
            val ndkVersion = "30.0.16248370"
            val sdk = providers.environmentVariable("ANDROID_HOME").orNull
            require(!sdk.isNullOrBlank() && Path.of(sdk).isAbsolute) {
                "Set ANDROID_HOME to the Android SDK containing NDK $ndkVersion"
            }
            llvmReadelf.fileValue(
                Path.of(sdk).normalize()
                    .resolve("ndk/$ndkVersion/toolchains/llvm/prebuilt/windows-x86_64/bin/llvm-readelf.exe")
                    .toFile(),
            )
        }
        if (arm64Digest != null) arm64Sha256.set(arm64Digest)
        x86_64Sha256.set(x86_64Digest)
        jnaOutput.set(outputRoot.map { it.dir("jna") })
        kotlinOutput.set(outputRoot.map { it.dir("kotlin") })
        jniOutput.set(outputRoot.map { it.dir("jniLibs") })
    }
    android.buildTypes.named("debug") {
        ndk {
            if (interactive) abiFilters.clear()
            abiFilters += abis
        }
    }
    if (retainedLab) {
        android.sourceSets.named("debug") { manifest.srcFile("src/retainedLab/AndroidManifest.xml") }
    }
    dependencies { debugImplementation(files(jna)) }
    androidComponents.onVariants(androidComponents.selector().withBuildType("debug")) { variant ->
        checkNotNull(variant.sources.kotlin).apply {
            addStaticSourceDirectory("src/retained/kotlin")
            if (interactive) addStaticSourceDirectory("src/interactiveLab/kotlin")
            addGeneratedSourceDirectory(stageSources, StageRetainedBinding::kotlinOutput)
        }
        checkNotNull(variant.sources.jniLibs).addGeneratedSourceDirectory(stageSources, StageRetainedBinding::jniOutput)
        val unitTest = checkNotNull(variant.hostTests[HostTestBuilder.UNIT_TEST_TYPE])
        checkNotNull(unitTest.sources.kotlin).apply {
            addStaticSourceDirectory("src/testRetained/kotlin")
            if (interactive) addStaticSourceDirectory("src/testInteractive/kotlin")
        }
        if (!interactive) {
            val instrumentation = checkNotNull(variant.deviceTests[DeviceTestBuilder.ANDROID_TEST_TYPE])
            checkNotNull(instrumentation.sources.kotlin).apply {
                addStaticSourceDirectory("src/androidTestRetained/kotlin")
                if (retainedLab) addStaticSourceDirectory("src/androidTestRetainedLab/kotlin")
            }
        }
    }
}

fun bindingDigest(property: String, value: String?): String {
    require(value != null && value.matches(Regex("[0-9a-fA-F]{64}"))) {
        "Use -P$property with exactly 64 hexadecimal characters"
    }
    return value.lowercase()
}

abstract class StageRetainedBinding @Inject constructor(
    private val fileSystem: FileSystemOperations,
    private val execOperations: ExecOperations,
) : DefaultTask() {
    @get:InputDirectory abstract val bindingDirectory: DirectoryProperty
    @get:Input abstract val interactiveAbi: Property<Boolean>
    @get:InputFile @get:Optional abstract val llvmReadelf: RegularFileProperty
    @get:Input @get:Optional abstract val arm64Sha256: Property<String>
    @get:Input abstract val x86_64Sha256: Property<String>
    @get:OutputDirectory abstract val kotlinOutput: DirectoryProperty
    @get:OutputDirectory abstract val jniOutput: DirectoryProperty
    @get:OutputDirectory abstract val jnaOutput: DirectoryProperty

    init {
        doNotTrackState("Verify retained binding inputs and staged outputs on every execution")
        // Gradle can create declared output directories before the task action runs.
        onlyIf("retained outputs have no redirected paths") {
            requireSafeOutputTrees(listOf(kotlinOutput, jniOutput, jnaOutput).map { it.get().asFile.toPath() })
            true
        }
    }

    @TaskAction
    fun stage() {
        val source = bindingDirectory.get().asFile.toPath()
        val interactive = interactiveAbi.get()
        requireSourceLayout(source, bindingAbis(interactive))
        // Keep the Kotlin and JNA digests in sync with generate_lab.py and verify.py, respectively.
        val kotlinDigest = if (interactive) {
            "eccdf5ec68d4de5f4f81d6001bdffe6f05e0d4792ad42ba1ca1ee48a768f6472"
        } else {
            "b9b850ae73c967ae9d4268129e9d9d88e018ffd795fd4e6e8a3b163750860011"
        }
        val nativeFiles = buildMap {
            if (!interactive) put("arm64-v8a/libwindows_compat.so", BindingFile(arm64Sha256.get(), elfMachine = 183))
            put("x86_64/libwindows_compat.so", BindingFile(x86_64Sha256.get(), elfMachine = 62))
        }
        val outputs = listOf(
            kotlinOutput.get().asFile.toPath() to mapOf(
                "windows_compat.kt" to BindingFile(kotlinDigest),
            ),
            jniOutput.get().asFile.toPath() to nativeFiles,
            jnaOutput.get().asFile.toPath() to mapOf(
                "jna.aar" to BindingFile("4dbeffffa665d97ad5aa7eee297531d3c841a86716ab7f774fd6956422b3cf38"),
            ),
        )
        outputs.forEach { (_, files) -> verifyFiles(source, files) }
        requireSafeOutputTrees(outputs.map { it.first })
        outputs.forEach { (destination, files) ->
            requireSafeOutputTree(destination.toAbsolutePath())
            fileSystem.sync {
                from(source.toFile()) { include(files.keys) }
                into(destination.toFile())
            }
            verifyFiles(destination, files)
        }
        if (interactive) {
            requireInteractiveExports(
                kotlinOutput.file("windows_compat.kt").get().asFile.toPath(),
                jniOutput.file("x86_64/libwindows_compat.so").get().asFile.toPath(),
                kotlinDigest,
            )
        }
    }

    private fun requireInteractiveExports(kotlinFile: Path, library: Path, kotlinDigest: String) {
        requireLocalFile(kotlinFile)
        requireLocalFile(library)
        val declarations = Files.newInputStream(kotlinFile, LinkOption.NOFOLLOW_LINKS).use { it.readAllBytes() }
        val actualDigest = HexFormat.of().formatHex(MessageDigest.getInstance("SHA-256").digest(declarations))
        require(actualDigest == kotlinDigest) { "Unexpected staged interactive Kotlin SHA-256" }
        val externalFunction = Regex("""\bexternal\s+fun\s+(`[^`\r\n]+`|[A-Za-z_][A-Za-z0-9_]*)\s*\(""")
        val required = externalFunction.findAll(declarations.toString(Charsets.UTF_8))
            .map { it.groupValues[1].trim('`') }.toSet()
        require(required.isNotEmpty()) { "No external functions found in the pinned interactive Kotlin" }

        val readelf = llvmReadelf.get().asFile.toPath()
        requireLocalFile(readelf)
        val output = ByteArrayOutputStream()
        val errors = ByteArrayOutputStream()
        val inspection = execOperations.exec {
            commandLine(readelf.toString(), "--dyn-syms", "--wide", library.toString())
            standardOutput = output
            errorOutput = errors
            isIgnoreExitValue = true
        }
        require(inspection.exitValue == 0 && errors.size() == 0) {
            "Pinned NDK llvm-readelf failed to inspect the staged interactive library"
        }
        // A numeric section index excludes undefined symbols. Only visible dynamic functions can satisfy JNA.
        val exportedFunction = Regex(
            """\s*\d+:\s+[0-9A-Fa-f]+\s+\d+\s+FUNC\s+(?:GLOBAL|WEAK)\s+(?:DEFAULT|PROTECTED)\s+[1-9]\d*\s+([A-Za-z_][A-Za-z0-9_]*)\s*""",
        )
        val exported = output.toString(Charsets.UTF_8).lineSequence()
            .mapNotNull { exportedFunction.matchEntire(it)?.groupValues?.get(1) }.toSet()
        require(exported.isNotEmpty()) { "No defined exported functions found in the staged interactive library" }
        val missing = required - exported
        require(missing.isEmpty()) {
            "Interactive library is missing ${missing.size} required dynamic function exports (first: ${missing.minOrNull()})"
        }
    }

    private data class BindingFile(val sha256: String, val elfMachine: Int? = null)

    private fun verifyFiles(directory: Path, files: Map<String, BindingFile>) {
        files.forEach { (name, expected) -> verifyFile(directory.resolve(name), expected) }
    }

    private fun verifyFile(path: Path, expected: BindingFile) {
        requireLocalFile(path)
        val digest = MessageDigest.getInstance("SHA-256")
        DigestInputStream(Files.newInputStream(path, LinkOption.NOFOLLOW_LINKS), digest).use { stream ->
            expected.elfMachine?.let { requireElfHeader(path, stream.readNBytes(ELF_HEADER_SIZE), it) }
            stream.copyTo(OutputStream.nullOutputStream())
        }
        require(HexFormat.of().formatHex(digest.digest()) == expected.sha256) {
            "Unexpected retained binding SHA-256 for $path"
        }
    }

    private fun requireElfHeader(path: Path, header: ByteArray, expectedMachine: Int) {
        // Match the ELF identification, version, type and machine checks in bindings/android/verify.py.
        require(header.size == ELF_HEADER_SIZE) { "Truncated retained binding ELF header for $path" }
        val fields = ByteBuffer.wrap(header).order(ByteOrder.LITTLE_ENDIAN)
        require(header.copyOf(7).contentEquals(byteArrayOf(0x7f, 0x45, 0x4c, 0x46, 2, 1, 1)) &&
            fields.getInt(20) == 1 && fields.getShort(52).toInt() == ELF_HEADER_SIZE && fields.getShort(16).toInt() == 3
        ) {
            "Expected a little-endian ELF64 shared object for $path"
        }
        val machine = fields.getShort(18).toInt()
        require(machine == expectedMachine) {
            "Wrong retained binding ELF machine for $path (expected $expectedMachine, found $machine)"
        }
    }

    companion object {
        private const val ELF_HEADER_SIZE = 64

        fun requireSafeOutputTrees(outputs: Iterable<Path>) {
            outputs.forEach { output ->
                val path = output.toAbsolutePath()
                require(path == path.normalize()) { "Expected a normalized retained output path: $path" }
                requireSafeOutputTree(path)
            }
        }

        private fun requireSafeOutputTree(output: Path) {
            val ancestors = generateSequence(output) { it.parent }.toList().asReversed()
            for (path in ancestors) {
                val attributes = try {
                    outputAttributes(path)
                } catch (missing: NoSuchFileException) {
                    val parent = path.parent ?: throw missing
                    // Distinguish a missing directory from an existing entry whose target is missing.
                    Files.newDirectoryStream(parent).use { children ->
                        require(children.none { it.fileName == path.fileName }) { "Unresolvable retained output path: $path" }
                    }
                    return
                }
                requireLocalOutput(path, attributes)
                require(attributes.isDirectory) { "Expected a retained output directory: $path" }
            }
            requireSafeOutputChildren(output)
        }

        private fun requireSafeOutputChildren(directory: Path) {
            Files.newDirectoryStream(directory).use { children ->
                children.forEach { child ->
                    val attributes = outputAttributes(child)
                    requireLocalOutput(child, attributes)
                    if (attributes.isDirectory) requireSafeOutputChildren(child)
                }
            }
        }

        private fun outputAttributes(path: Path): BasicFileAttributes =
            Files.readAttributes(path, BasicFileAttributes::class.java, LinkOption.NOFOLLOW_LINKS)

        private fun requireLocalOutput(path: Path, attributes: BasicFileAttributes) {
            require(!attributes.isSymbolicLink && !attributes.isOther &&
                (attributes.isDirectory || attributes.isRegularFile) && path.toRealPath() == path
            ) {
                "Expected a local retained output path without links: $path"
            }
        }

        fun bindingAbis(interactive: Boolean): List<String> =
            if (interactive) listOf("x86_64") else listOf("arm64-v8a", "x86_64")

        fun requireSourceLayout(stage: Path, abis: List<String>) {
            val audit = stage.parent
            require(Files.isDirectory(audit) && audit.toRealPath() == audit) { "Expected repository .audit directory" }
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
