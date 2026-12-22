import java.util.Base64

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

android {
    // namespace 与 applicationId 分开:applicationId 与 Flutter 现版相同
    // (dev.littlelaw.littlelaw),原生版验收后可覆盖安装、数据目录延续;
    // namespace 独立,避免与现版 R 类/资源命名耦合。
    namespace = "dev.littlelaw.android"
    compileSdk = 35
    // 写死与 CI/本地 SDK 一致的 build-tools;不写 AGP 默认找
    // 34.0.0,只有 35.0.0 的机器直接构建失败。
    buildToolsVersion = "35.0.0"
    // NDK 版本不写死:用本机已装版本;CMake 构建 JNI 桥时需要。
    // ndkVersion = "27.0.12077973"

    defaultConfig {
        applicationId = "dev.littlelaw.littlelaw"
        // minSdk 26(Android 8):无障碍手势注入需 API 24+,
        // MediaProjection 需 21+,通知渠道 26+;再低收益小、适配账大。
        minSdk = 26
        targetSdk = 35
        // 正式版定版 3.1.0;versionCode = major*10000+minor*100+patch,
        // 必须大于现 Flutter 版 47 才能覆盖安装、数据延续。
        versionCode = 30107
        versionName = "3.1.7"

        // 只出主流 ABI;arm64 为真机主目标,x86_64 供模拟器。
        ndk {
            abiFilters += listOf("arm64-v8a", "armeabi-v7a", "x86_64")
        }
        externalNativeBuild {
            cmake {
                cppFlags += "-std=c++17"
                arguments += "-DANDROID_STL=c++_static"
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
            // 发布签名沿用现版 key.properties/环境变量方案,骨架阶段不接,
            // 接入时照抄 app/android/app/build.gradle.kts 的 signingConfigs。
        }
    }

    externalNativeBuild {
        cmake {
            path = file("src/main/cpp/CMakeLists.txt")
            version = "3.22.1"
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlin {
        compilerOptions { jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17) }
    }
    // buildConfig:关于页版本读 BuildConfig.VERSION_NAME,单点维护。
    buildFeatures { compose = true; buildConfig = true }
    packaging {
        resources { excludes += "/META-INF/{AL2.0,LGPL2.1}" }
        jniLibs { useLegacyPackaging = false }
    }
}

// 图标 PNG 是生成物(base64 源解码,不入库)。CI 直接跑 gradlew
// 不经 build.sh,故挂到 preBuild 保证任何入口先解码,否则
// aapt 链接 @mipmap/ic_launcher 失败。
val decodeIcons = tasks.register("decodeIcons") {
    val source = rootProject.file("../../app/tool/icon_assets/android/app/src/main/res")
    val icons = fileTree(source) { include("mipmap-*/*.png.b64") }
    val destination = project.file("src/main/res")
    inputs.files(icons)
    doLast {
        check(!icons.isEmpty) { "找不到 Android 图标源" }
        icons.forEach { encoded ->
            val target = destination.resolve(encoded.relativeTo(source).path.removeSuffix(".b64"))
            target.parentFile.mkdirs()
            target.writeBytes(Base64.getMimeDecoder().decode(encoded.readBytes()))
        }
    }
}
tasks.named("preBuild") { dependsOn(decodeIcons) }

// 打包前校验三 ABI 的 libllcore.so 都在 jniLibs:arm64-v8a 真机、
// armeabi-v7a 老设备、x86_64 模拟器,缺任何一个都在构建期明确
// 报错,而不是装到对应设备才 code=-100。只挂 merge*NativeLibs
// (真正打包 .so 的任务),不挡纯逻辑单测 testDebugUnitTest。
val verifyNativeLibs = tasks.register("verifyNativeLibs") {
    description = "校验 jniLibs 三 ABI libllcore.so 齐全"
    doLast {
        val abis = listOf("arm64-v8a", "armeabi-v7a", "x86_64")
        val missing = abis.filter { abi ->
            !layout.projectDirectory
                .file("src/main/jniLibs/$abi/libllcore.so").asFile.isFile
        }
        if (missing.isNotEmpty()) {
            throw GradleException(
                "jniLibs 缺 ${missing.joinToString()} 的 libllcore.so。" +
                    "先在 native/android 执行 ./build.sh --core-only " +
                    "(cargo-ndk 三 ABI 构建),再打包;缺 ABI 的 APK " +
                    "装到对应设备会加载原生库失败(code=-100)。",
            )
        }
    }
}
tasks.matching { it.name.matches(Regex("merge.*NativeLibs")) }
    .configureEach { dependsOn(verifyNativeLibs) }

dependencies {
    val composeBom = platform("androidx.compose:compose-bom:2024.12.01")
    implementation(composeBom)
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.activity:activity-compose:1.9.3")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.8.7")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-graphics")
    implementation("androidx.compose.material3:material3")
    // 线性图标集(Outlined);R8 会裁掉未用图标。
    implementation("androidx.compose.material:material-icons-extended")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")
    // 扫码配对 QR 编解码:只用 ZXing core(纯 Java,约 0.5MB,
    // 无 native 库)。不用 CameraX(多 AAR + lifecycle 传递依赖,
    // 体积数 MB)也不用 zxing-android-embedded(自带 Activity 与
    // 资源,与 Compose 单 Activity 架构冲突);相机预览/取帧走
    // 框架 Camera2 API,帧解码与「我的二维码」生成走 ZXing core。
    implementation("com.google.zxing:core:3.5.3")

    testImplementation("junit:junit:4.13.2")
}
