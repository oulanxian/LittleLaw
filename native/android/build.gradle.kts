// 版本组合为已知稳定搭配(AGP 8.7 / Kotlin 2.0 / Compose BOM 2024.12)。
// 注意:Flutter 现版已在 AGP 9.1.1 + Kotlin 2.3.20 + compileSdk 36,
// 本壳尚未在该组合下验证;升级时连同 compile/targetSdk 一并改并真机回归。
// 见 README「未验证项」。
plugins {
    id("com.android.application") version "8.7.3" apply false
    id("org.jetbrains.kotlin.android") version "2.0.21" apply false
    id("org.jetbrains.kotlin.plugin.compose") version "2.0.21" apply false
}
