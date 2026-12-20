# LittleLaw 3.0.0 打包说明

四端版本定版 **3.0.0**，单点维护位置：

| 平台 | 版本字段 | 位置 |
|---|---|---|
| iOS / macOS | `MARKETING_VERSION 3.0.0` / `CURRENT_PROJECT_VERSION 30000` | `native/apple/App/project.yml` |
| Android | `versionName "3.0.0"` / `versionCode 30000` | `native/android/app/build.gradle.kts` |
| Windows / Linux(Qt) | `project(... VERSION 3.0.0)`，经 `LL_APP_VERSION` 注入关于页 | `native/qt/CMakeLists.txt` |
| Rust 内核 | `version = "3.0.0"`(llcore / llcrypto / llwebrtc) | `native/*/Cargo.toml` |

build 号编码统一为 `major*10000 + minor*100 + patch`(3.0.0 → 30000)，
大于现 Flutter 版 `2.6.36+47` 的 47，Android / iOS 可覆盖安装、数据延续。

## 各平台产物与脚本

- **Windows** `littlelaw.nsi`：NSIS 引导式安装器（开始菜单 + 桌面快捷方式 +
  控制面板卸载项，装到 `%ProgramFiles%\LittleLaw`）。输入是
  `cmake --install` 的 staging `bin` 目录（exe + llcore.dll + windeployqt
  部署的 Qt DLL / platforms 插件）。未做 Authenticode 签名，
  SmartScreen 可能拦截，选「更多信息 → 仍要运行」。
- **Linux** `package-linux.sh <staging> [out]`：出
  `LittleLaw-3.0.0-linux-x86_64.tar.gz`（内含 `install.sh` /
  `uninstall.sh` / 桌面入口，默认装 `~/.local` 免 root），
  `dpkg-deb` 可用时另出 `LittleLaw_3.0.0_amd64.deb`（装 `/opt/littlelaw`）。
  不内嵌 Qt，需系统 Qt6 Widgets 运行时。
- **macOS** `native/apple/package.sh dmg`：hdiutil 打
  `LittleLaw-3.0.0-macOS.dmg`（拖拽到 Applications），同时保留原
  `LittleLaw-macOS-unsigned.zip`。ad-hoc 签名、未公证，首次打开右键「打开」。
- **iOS** `native/apple/package.sh ios`：未签名 IPA，须 AltStore /
  SideStore / Sideloadly 以自己的 Apple ID 重签安装（免费账号 7 天过期；
  重签剥掉 App Group / 组播 entitlements，Broadcast 扩展与局域网组播
  发现可能受限）。不能直接装真机、不能上 TestFlight / App Store。
- **Android**：当前 CI 只打 `assembleDebug`，APK 为 **debug 密钥签名**。
  可直接装真机，但：不能上架任何应用商店；debug 密钥人人可生成，
  无法证明来源；与正式签名版签名不同，未来切正式签名时需先卸载
  （数据不延续，除非提前导出备份）。`build.gradle.kts` 的 release
  类型未接签名配置（无 `signingConfigs`），`assembleRelease` 产物为
  未签名 APK、无法直接安装。正式签名需接入现版 keystore 方案
  （`key.properties` / CI Secrets），不要把 keystore 明文入库。

## CI 建议片段（workflow 无写入权限，需人工合入）

以下片段供合入 `.github/workflows/` 时直接粘贴；本仓库代码侧已就绪，
workflow 未改。

### native-qt.yml · qt-windows 追加 NSIS 安装器

插在「打 zip」之后、「上传 Windows zip」之前；上传步骤的 `path`
改为多行同时带上 setup.exe（或另加一个 upload-artifact 步骤）。

```yaml
      - name: 安装 NSIS
        shell: pwsh
        run: |
          choco install nsis -y --no-progress
          # choco 的 nsis 包不一定把 makensis 加进 PATH,手动补上
          "C:\Program Files (x86)\NSIS" | Out-File -FilePath $env:GITHUB_PATH -Encoding utf8 -Append

      - name: 打 NSIS 安装器
        shell: pwsh
        run: |
          makensis /V3 `
            "/DSTAGING_DIR=$PWD\staging\littlelaw-qt-windows-x64\bin" `
            "/DOUTFILE=$PWD\LittleLaw-3.0.0-windows-x64-setup.exe" `
            native\qt\packaging\littlelaw.nsi
          if ($LASTEXITCODE -ne 0) { throw "makensis 失败:$LASTEXITCODE" }
          Get-Item LittleLaw-3.0.0-windows-x64-setup.exe |
            Format-Table Name, Length
```

上传步骤改为：

```yaml
      - name: 上传 Windows zip + 安装器
        if: success()
        uses: actions/upload-artifact@v4
        with:
          name: littlelaw-qt-windows-x64
          path: |
            littlelaw-qt-windows-x64.zip
            LittleLaw-3.0.0-windows-x64-setup.exe
          if-no-files-found: error
```

注：NSIS 脚本的图标取 `native/qt/resources/app_icon.ico`（生成物），
cmake 配置阶段已由 decode_icons.sh 解码，CI 顺序上在打包前已存在。

### native-qt.yml · qt-linux 换用 package-linux.sh

替换「组装 staging 并打 tar.gz」一步的打包部分（staging 组装与
冒烟运行不变）：

```yaml
      - name: 打 tar.gz + deb
        run: |
          bash native/qt/packaging/package-linux.sh \
            staging/littlelaw-qt-linux-x86_64 .
          ls -lh LittleLaw-3.0.0-linux-x86_64.tar.gz \
                 LittleLaw_3.0.0_amd64.deb
```

上传步骤 `path` 改为两行（tar.gz + deb），artifact 名不变。
注意产物文件名由 `littlelaw-qt-linux-x86_64.tar.gz` 变为
`LittleLaw-3.0.0-linux-x86_64.tar.gz`，native-release.yml 里
按 artifact 名下载、不按文件名匹配，不受影响；但其 notes 文案
需同步（见下）。

### native-apple.yml · macOS 追加 dmg

「打包 macOS .app」一步改为打 dmg（内部含 mac 构建，zip 照常产出）：

```yaml
      - name: 打包 macOS dmg(+ zip)
        if: always()
        run: bash native/apple/package.sh dmg
```

上传步骤追加一个 artifact（或把 dmg 并入现有 macOS artifact 的
多行 path）：

```yaml
      - name: 上传 macOS dmg
        if: always()
        uses: actions/upload-artifact@v4
        with:
          name: littlelaw-macos-dmg
          path: native/apple/dist/LittleLaw-*-macOS.dmg
          if-no-files-found: warn
```

### native-release.yml · 3.0.0 正式版

- 默认 `tag` 改 `v3.0.0`，去掉 `--prerelease`（create 与 edit 两处），
  标题改 `LittleLaw 3.0.0`。
- 下载 artifacts 时追加 `--name littlelaw-macos-dmg`，打包 zip 的
  循环列表追加 `littlelaw-macos-dmg`。
- notes 换成仓库外 `LittleLaw-3.0.0-Release说明.md` 的内容
  （或把该文件入库后 `--notes-file` 指向它）。
- 三个 run id 默认值换成 3.0.0 定版后三条 CI 的成功运行 ID。

### Android 正式签名（可选，后续）

接入现版 keystore 后，native-android.yml 追加
`./gradlew assembleRelease` 并上传
`app/build/outputs/apk/release/app-release.apk`；keystore 与密码
走 GitHub Secrets 解码，不入库。在此之前 Release 里如实标注
debug 签名限制（见上）。
