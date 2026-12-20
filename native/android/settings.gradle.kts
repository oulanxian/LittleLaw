// LittleLaw Android 原生壳(Compose)。与 Flutter 版 app/android 独立,
// 只共享 applicationId 与 Rust 内核 C ABI,不共享构建脚本。
pluginManagement {
    repositories {
        // 与现版一致:本地走阿里云镜像加速,CI 直连官方源
        // (阿里云代理对缺失构件返回 502 会中断 Gradle 解析)。
        if (System.getenv("CI") == null) {
            maven { url = uri("https://maven.aliyun.com/repository/google") }
            maven { url = uri("https://maven.aliyun.com/repository/central") }
            maven { url = uri("https://maven.aliyun.com/repository/gradle-plugin") }
        }
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}
dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        if (System.getenv("CI") == null) {
            maven { url = uri("https://maven.aliyun.com/repository/google") }
            maven { url = uri("https://maven.aliyun.com/repository/central") }
        }
        google()
        mavenCentral()
    }
}
rootProject.name = "LittleLawAndroid"
include(":app")
