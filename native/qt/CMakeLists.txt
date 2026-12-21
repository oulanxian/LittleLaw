cmake_minimum_required(VERSION 3.16)
# 正式版定版 3.1.0(四端统一;发版只改这一处,经 LL_APP_VERSION
# 注入 main/about 与 packaging 脚本读取)。
project(littlelaw-qt VERSION 3.1.3 LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_AUTOMOC ON)
set(CMAKE_AUTORCC ON)

find_package(Qt6 REQUIRED COMPONENTS Widgets Network)
# 摄像头扫码可选:有 Qt Multimedia 才启用(Windows 官方 Qt 包带,
# Linux CI 的 qt6-base-dev 不带,此时扫码走图片导入/粘贴兜底)。
find_package(Qt6 COMPONENTS Multimedia MultimediaWidgets QUIET)

# Rust 内核 llcore(C ABI)。默认链接 native/target/debug 的 debug 产物,
# 可用 -DLLCORE_LIB=/path/to/<库> 覆盖(例如 release 构建)。
#   Linux:   libllcore.so
#   Windows: llcore.dll.lib(MSVC 链接用导入库,运行时 llcore.dll 随包分发)
get_filename_component(LL_NATIVE_DIR "${CMAKE_CURRENT_SOURCE_DIR}/.." ABSOLUTE)
if(WIN32)
  set(LLCORE_LIB_DEFAULT "${LL_NATIVE_DIR}/target/debug/llcore.dll.lib")
else()
  set(LLCORE_LIB_DEFAULT "${LL_NATIVE_DIR}/target/debug/libllcore.so")
endif()
set(LLCORE_LIB "${LLCORE_LIB_DEFAULT}"
    CACHE FILEPATH "Path to llcore link library (libllcore.so / llcore.dll.lib)")
if(NOT EXISTS "${LLCORE_LIB}")
  message(FATAL_ERROR
    "找不到 ${LLCORE_LIB}\n"
    "先构建内核:cd ${LL_NATIVE_DIR} && cargo build -p llcore")
endif()
get_filename_component(LLCORE_LIB_DIR "${LLCORE_LIB}" DIRECTORY)
# 运行时要随包分发的内核动态库(Windows 与导入库同目录的 llcore.dll)。
if(WIN32)
  set(LLCORE_RUNTIME_LIB "${LLCORE_LIB_DIR}/llcore.dll")
else()
  set(LLCORE_RUNTIME_LIB "${LLCORE_LIB}")
endif()
if(NOT EXISTS "${LLCORE_RUNTIME_LIB}")
  message(FATAL_ERROR "找不到 llcore 运行时库 ${LLCORE_RUNTIME_LIB}")
endif()

# 图标 PNG/ICO 是生成物(base64 源解码,不入库):配置时
# 缺失则自动解码,保证干净 checkout 也能编出带图标的包。
if(NOT EXISTS "${CMAKE_CURRENT_SOURCE_DIR}/resources/icon.png"
   OR NOT EXISTS "${CMAKE_CURRENT_SOURCE_DIR}/resources/app_icon.ico")
  if(WIN32)
    # Avoid resolving bash to the Windows Subsystem for Linux launcher.
    file(MAKE_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}/resources")
    execute_process(
      COMMAND powershell.exe -NoProfile -NonInteractive -Command
        "$ErrorActionPreference='Stop'; $src='../../app/tool/icon_assets/'; [IO.File]::WriteAllBytes('resources/icon.png',[Convert]::FromBase64String([IO.File]::ReadAllText($src+'linux/icon.png.b64'))); [IO.File]::WriteAllBytes('resources/app_icon.ico',[Convert]::FromBase64String([IO.File]::ReadAllText($src+'windows/runner/resources/app_icon.ico.b64')))"
      WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
      RESULT_VARIABLE LL_ICON_RESULT)
  else()
    find_program(BASH_EXECUTABLE bash)
    if(BASH_EXECUTABLE)
      execute_process(
        COMMAND "${BASH_EXECUTABLE}" "${CMAKE_CURRENT_SOURCE_DIR}/decode_icons.sh"
        RESULT_VARIABLE LL_ICON_RESULT)
    endif()
  endif()
  if(NOT LL_ICON_RESULT EQUAL 0)
    message(WARNING "图标解码失败,窗口图标将缺失")
  endif()
endif()
# Rust WebRTC llwebrtc(C ABI,见 llwebrtc/include/llrtc.h)。
# 默认与 llcore 同目录(target/debug|release);可用
# -DLLWEBRTC_LIB=/path 覆盖。CI workflow 只构建 llcore,
# 故此处缺失时在配置期 cargo build -p llwebrtc 兜底
# (profile 与 LLCORE_LIB 路径一致);仍产不出则警告降级
# 为不可用桩(远控明确报错/通话回退帧通道),不挡整包。
if(WIN32)
  set(LLWEBRTC_LIB_DEFAULT "${LLCORE_LIB_DIR}/llwebrtc.dll.lib")
  set(LLWEBRTC_RUNTIME_DEFAULT "${LLCORE_LIB_DIR}/llwebrtc.dll")
else()
  set(LLWEBRTC_LIB_DEFAULT "${LLCORE_LIB_DIR}/libllwebrtc.so")
  set(LLWEBRTC_RUNTIME_DEFAULT "${LLCORE_LIB_DIR}/libllwebrtc.so")
endif()
# 不用 CACHE 固化默认值:LLCORE_LIB 改指 debug/release 后,
# 派生的 llwebrtc 路径必须跟着变;缓存住旧路径会链错 profile
# 的 DLL(或误判缺失降级桩)。显式 -DLLWEBRTC_LIB= 仍优先
# (DEFINED 含 cache 条目)。
if(NOT DEFINED LLWEBRTC_LIB)
  set(LLWEBRTC_LIB "${LLWEBRTC_LIB_DEFAULT}")
endif()
option(LLWEBRTC_BUILD "缺失时 cargo build -p llwebrtc 兜底" ON)
if(NOT EXISTS "${LLWEBRTC_LIB}" AND LLWEBRTC_BUILD)
  find_program(CARGO_EXECUTABLE cargo
    HINTS "$ENV{HOME}/.cargo/bin" "$ENV{USERPROFILE}/.cargo/bin")
  if(CARGO_EXECUTABLE)
    # profile 只看 LLCORE_LIB 所在目录名(target/debug|release),
    # 不用整路径 MATCHES "release":路径其它段含 release 字样
    # (用户名/目录名)会误判。目录名非 debug/release 时按
    # debug 兜底,产物仍落 target/debug,与默认路径不一致时
    # 下方 EXISTS 检查会如实降级并警告,不链错库。
    get_filename_component(LLCORE_LIB_DIR_NAME "${LLCORE_LIB_DIR}" NAME)
    string(TOLOWER "${LLCORE_LIB_DIR_NAME}" LLCORE_LIB_DIR_NAME)
    if(LLCORE_LIB_DIR_NAME STREQUAL "release")
      set(LLWEBRTC_CARGO_PROFILE --release)
    else()
      set(LLWEBRTC_CARGO_PROFILE "")
    endif()
    message(STATUS
      "llwebrtc 缺失,配置期 cargo build -p llwebrtc 兜底"
      "(${LLWEBRTC_CARGO_PROFILE})…")
    # --target-dir 钉死产物位置:环境里若设了 CARGO_TARGET_DIR,
    # cargo 默认产物不在 native/target 下,下方 EXISTS 永远
    # 找不到而误降级桩。--locked 防配置期改写 Cargo.lock。
    execute_process(
      COMMAND "${CARGO_EXECUTABLE}" build -p llwebrtc
              ${LLWEBRTC_CARGO_PROFILE} --locked
              --target-dir "${LL_NATIVE_DIR}/target"
      WORKING_DIRECTORY "${LL_NATIVE_DIR}"
      RESULT_VARIABLE LLWEBRTC_CARGO_RESULT)
    if(NOT LLWEBRTC_CARGO_RESULT EQUAL 0)
      message(WARNING
        "cargo build -p llwebrtc 失败(${LLWEBRTC_CARGO_RESULT}),"
        "WebRTC 降级为不可用桩,远控报错/通话回退帧通道")
    endif()
  else()
    message(WARNING
      "找不到 cargo,无法兜底构建 llwebrtc,WebRTC 降级为不可用桩")
  endif()
endif()
if(EXISTS "${LLWEBRTC_LIB}")
  get_filename_component(LLWEBRTC_LIB_DIR "${LLWEBRTC_LIB}" DIRECTORY)
  if(WIN32)
    set(LLWEBRTC_RUNTIME_LIB "${LLWEBRTC_LIB_DIR}/llwebrtc.dll")
  else()
    set(LLWEBRTC_RUNTIME_LIB "${LLWEBRTC_LIB}")
  endif()
endif()
# 链接库与运行时库必须都在才算可用:Windows 若只有
# llwebrtc.dll.lib 而 llwebrtc.dll 缺失,链上 exe 也随包
# 带不走 DLL,冒烟/用户机直接 0xC0000135 起不来——
# 宁可降级不可用桩明确报错,不打包坏 exe。
if(EXISTS "${LLWEBRTC_LIB}" AND EXISTS "${LLWEBRTC_RUNTIME_LIB}")
  set(LL_HAVE_LLWEBRTC ON)
  message(STATUS "llwebrtc 已链接:${LLWEBRTC_LIB}")
else()
  set(LL_HAVE_LLWEBRTC OFF)
  message(WARNING
    "缺 llwebrtc(链接库 ${LLWEBRTC_LIB} / 运行时 "
    "${LLWEBRTC_RUNTIME_LIB}):WebRTC 编为不可用桩,远控"
    "明确报错/通话回退帧通道。先 cd ${LL_NATIVE_DIR} && "
    "cargo build -p llwebrtc,或 -DLLWEBRTC_LIB= 指定路径。")
endif()

set(LL_QT_SOURCES
  src/main.cpp
  src/engine.cpp
  src/mainwindow.cpp
  src/dialogs.cpp
  src/media.cpp
  src/llrtc_peer.cpp
  src/webrtc_sessions.cpp
  src/mf_h264.cpp
  src/mf_h264.h
  src/input_inject.cpp
  src/media.h
  src/llrtc_peer.h
  src/webrtc_sessions.h
  src/qrcode.cpp
  src/backup.cpp
  src/engine.h
  src/qrcode.h
  src/backup.h
  src/mainwindow.h
  src/widgets.h
  src/icons.h
  src/theme.h
  src/demo.h
)
# qrc 内嵌窗口图标;Windows 另加 .rc 给 exe 本体图标。
list(APPEND LL_QT_SOURCES resources/resources.qrc)
if(WIN32 AND EXISTS "${CMAKE_CURRENT_SOURCE_DIR}/resources/app_icon.ico")
  list(APPEND LL_QT_SOURCES resources/app_icon.rc)
endif()
add_executable(littlelaw-qt ${LL_QT_SOURCES})
if(WIN32)
  # GUI 子系统(/SUBSYSTEM:WINDOWS):双击启动不再额外开终端窗口。
  # 控制台日志改可选:main.cpp 里 --console 时 AllocConsole,
  # 从终端带 --help/--selftest-*/--screenshot 启动时 AttachConsole
  # 附着父终端输出,--demo 本身不带控制台(要日志加 --console)。
  set_target_properties(littlelaw-qt PROPERTIES WIN32_EXECUTABLE TRUE)
  # WinMain 入口由 Qt EntryPoint 库提供(转调 main 并做参数
  # UTF-8 转换);Qt6::Core 多数配置已自动带上,这里显式补链
  # 兜底,避免个别 Qt 包/配置下 WIN32_EXECUTABLE 链接缺 WinMain。
  if(TARGET Qt6::EntryPointPrivate)
    target_link_libraries(littlelaw-qt PRIVATE Qt6::EntryPointPrivate)
  elseif(TARGET Qt6::EntryPoint)
    target_link_libraries(littlelaw-qt PRIVATE Qt6::EntryPoint)
  endif()
endif()
target_include_directories(littlelaw-qt PRIVATE
  src
  "${LL_NATIVE_DIR}/llcore/include"
  "${LL_NATIVE_DIR}/llwebrtc/include"
)
target_link_libraries(littlelaw-qt PRIVATE Qt6::Widgets Qt6::Network "${LLCORE_LIB}")
if(LL_HAVE_LLWEBRTC)
  target_compile_definitions(littlelaw-qt PRIVATE LL_HAVE_LLWEBRTC=1)
  target_link_libraries(littlelaw-qt PRIVATE "${LLWEBRTC_LIB}")
endif()
if(WIN32)
  # Media Foundation H264 硬解/硬编(mf_h264.cpp)+ 输入注入
  # (input_inject.cpp SendInput)。库对应关系:
  # mfplat=MFStartup/MFShutdown/MFCreateMediaType/
  # MFCreateSample/MFCreateMemoryBuffer(本壳用到的 MF 函数
  # 全在 mfplat.dll,MFGet/SetAttributeSize 是 mfapi.h 内联,
  # 不链 mf.lib 以免无谓引入 mf.dll 硬依赖),
  # mfuuid=MF_MT_*/MFVideoFormat_*/MFMediaType_Video/
  # IID_IMFTransform,strmiids=CODECAPI_AVLowLatencyMode GUID,
  # wmcodecdspuuid=CLSID_CMSH264DecoderMFT(wmcodecdsp.h 的
  # CLSID 在此库,不在 mfuuid/strmiids——缺它 LNK2001,
  # 3.1.0 Windows CI 第二轮即栽于此;微软文档 Video
  # Stabilization MFT 页同述 wmcodecdsp.h 须链此库),
  # ole32=CoCreateInstance/CoInitializeEx,user32=SendInput/
  # VkKeyScanW(后两者虽在 MSVC 默认库里,显式链防配置差异)。
  # mf_h264.cpp 已在 LL_QT_SOURCES(非 Windows 编为不可用桩);
  # Windows 真实现含 H264 硬解 + 硬编(硬件 MFT 优先、
  # CMSH264EncoderMFT 兜底,CLSID 同在 wmcodecdspuuid)。
  # oleaut32=VariantInit/VariantClear(ICodecAPI 参数)。
  target_link_libraries(littlelaw-qt PRIVATE
    mfplat mfuuid strmiids wmcodecdspuuid ole32 oleaut32 user32)
  if(MSVC)
    # mfplat.dll 延迟加载:Windows Server(未装 Media
    # Foundation 角色功能)/N 版(无 Media Feature Pack)没有
    # mfplat.dll,硬导入会让 exe 在 loader 阶段就起不来
    # (0xC0000135/缺 DLL 模态框,CI Server runner 冒烟同理),
    # 远控/通话的失败诊断根本没机会跑。延迟加载后首次
    # MFStartup 才触发加载,mf_h264.cpp 以 SEH 捕获缺失并
    # 如实报错。delayimp.lib 是延迟加载 helper。
    target_link_libraries(littlelaw-qt PRIVATE delayimp)
    target_link_options(littlelaw-qt PRIVATE "/DELAYLOAD:mfplat.dll")
  endif()
elseif(UNIX)
  # 输入注入 dlopen libX11/libXtst。
  target_link_libraries(littlelaw-qt PRIVATE ${CMAKE_DL_LIBS})
endif()
target_compile_definitions(littlelaw-qt PRIVATE
  LL_APP_VERSION="${PROJECT_VERSION}")
if(Qt6Multimedia_FOUND)
  target_link_libraries(littlelaw-qt PRIVATE Qt6::Multimedia)
  if(Qt6MultimediaWidgets_FOUND)
    target_link_libraries(littlelaw-qt PRIVATE Qt6::MultimediaWidgets)
  endif()
  target_compile_definitions(littlelaw-qt PRIVATE LL_HAVE_QT_MULTIMEDIA=1)
  message(STATUS "Qt Multimedia 已启用:摄像头扫码可用")
else()
  message(STATUS "无 Qt Multimedia:扫码走图片导入/粘贴兜底")
endif()
if(MSVC)
  # 源码含中文字符串字面量,不加 /utf-8 会按系统代码页误读(C4819/乱码)。
  target_compile_options(littlelaw-qt PRIVATE /utf-8)
endif()
# 运行时从构建产物旁定位内核库,免装系统路径。
# 安装布局:bin/littlelaw-qt + lib/libllcore.so(INSTALL_RPATH 相对定位)。
if(LL_HAVE_LLWEBRTC)
  set(LL_BUILD_RPATH "${LLCORE_LIB_DIR};${LLWEBRTC_LIB_DIR}")
else()
  set(LL_BUILD_RPATH "${LLCORE_LIB_DIR}")
endif()
set_target_properties(littlelaw-qt PROPERTIES
  BUILD_RPATH "${LL_BUILD_RPATH}"
  INSTALL_RPATH "$ORIGIN/../lib"
)

# ---- 打包(cmake --install <build> --prefix <staging>)----
# Linux:staging 即 tar.gz 内容(bin/ + lib/),Qt6 运行时靠系统安装,
#        包内 README 由 CI workflow 写入并注明依赖;install 末尾
#        另在 staging 根生成 LittleLaw-<版本>_amd64.deb,随 tar
#        上传后发版侧可提取 deb 直发 Release。
# Windows:staging 即 zip 内容(bin/ 下 exe + llcore.dll +
#        windeployqt 部署的 Qt DLL 与 platforms/ 插件);install
#        末尾另在 staging 根生成
#        LittleLaw-<版本>-windows-x64-setup.exe(NSIS),随 zip
#        上传后发版侧可提取 setup.exe 直发 Release。
# 两者生成失败都只警告不阻断 staging 本体。
# 注:Windows 用 GUI 子系统(WIN32_EXECUTABLE,双击无终端窗口);
# --help/--selftest-* 从终端启动时 main.cpp AttachConsole 回父
# 终端输出,--console 显式开控制台看日志,CI --help 冒烟不受影响。
install(TARGETS littlelaw-qt RUNTIME DESTINATION bin)
if(WIN32)
  install(FILES "${LLCORE_RUNTIME_LIB}" DESTINATION bin)
  if(LL_HAVE_LLWEBRTC AND EXISTS "${LLWEBRTC_RUNTIME_LIB}")
    install(FILES "${LLWEBRTC_RUNTIME_LIB}" DESTINATION bin)
  endif()
  find_program(WINDEPLOYQT_EXECUTABLE windeployqt
    HINTS "${Qt6_DIR}/../../../bin")
  if(WINDEPLOYQT_EXECUTABLE)
    install(CODE "
      message(STATUS \"windeployqt 部署 Qt 运行时到 \${CMAKE_INSTALL_PREFIX}/bin\")
      execute_process(
        COMMAND \"${WINDEPLOYQT_EXECUTABLE}\" --release --no-translations
                \"\${CMAKE_INSTALL_PREFIX}/bin/littlelaw-qt.exe\"
        RESULT_VARIABLE _windeployqt_result)
      if(NOT _windeployqt_result EQUAL 0)
        message(FATAL_ERROR \"windeployqt 失败:\${_windeployqt_result}\")
      endif()
    ")
  else()
    message(WARNING
      "找不到 windeployqt,Windows 安装包将缺 Qt DLL/插件,不可直接运行")
  endif()
  # NSIS 引导安装器(packaging/littlelaw.nsi,输入 staging/bin,
  # 含 windeployqt 产物,故排在 windeployqt 之后):setup.exe 放
  # staging 根(与 bin/ 平级,不被 NSI 的 File /r 卷入自身)。
  # makensis 缺失或失败只警告,不阻断 zip 本体。
  find_program(MAKENSIS_EXECUTABLE makensis
    HINTS "C:/Program Files (x86)/NSIS" "C:/Program Files/NSIS")
  if(MAKENSIS_EXECUTABLE)
    install(CODE "
      set(_ll_staging_bin \"\${CMAKE_INSTALL_PREFIX}/bin\")
      set(_ll_setup_exe \"\${CMAKE_INSTALL_PREFIX}/LittleLaw-${PROJECT_VERSION}-windows-x64-setup.exe\")
      string(REPLACE \"/\" \"\\\\\" _ll_staging_bin_win \"\${_ll_staging_bin}\")
      string(REPLACE \"/\" \"\\\\\" _ll_setup_exe_win \"\${_ll_setup_exe}\")
      message(STATUS \"makensis 打安装器 \${_ll_setup_exe}\")
      execute_process(
        COMMAND \"${MAKENSIS_EXECUTABLE}\" /V3
                \"/DSTAGING_DIR=\${_ll_staging_bin_win}\"
                \"/DOUTFILE=\${_ll_setup_exe_win}\"
                \"/DAPP_VERSION=${PROJECT_VERSION}\"
                \"/DAPP_VERSION_4=${PROJECT_VERSION}.0\"
                \"${CMAKE_CURRENT_SOURCE_DIR}/packaging/littlelaw.nsi\"
        RESULT_VARIABLE _makensis_result)
      if(NOT _makensis_result EQUAL 0)
        message(WARNING \"makensis 失败:\${_makensis_result},staging 无 setup.exe,zip 本体不受影响\")
      endif()
    ")
  else()
    message(WARNING
      "找不到 makensis,跳过 NSIS 安装器(装 NSIS 后重新 cmake 配置可生成 setup.exe)")
  endif()
else()
  install(FILES "${LLCORE_RUNTIME_LIB}" DESTINATION lib)
  if(LL_HAVE_LLWEBRTC AND EXISTS "${LLWEBRTC_RUNTIME_LIB}")
    install(FILES "${LLWEBRTC_RUNTIME_LIB}" DESTINATION lib)
  endif()
  if(CMAKE_SYSTEM_NAME STREQUAL "Linux")
    # .deb(packaging/package-linux.sh,输入 staging 本身):
    # deb 放 staging 根,随 CI tar 上传后可提取直发。脚本同时
    # 产的内层 tar.gz 删掉——CI 外层 tar 已含整个 staging,
    # 留着只会双份体积。失败/无 dpkg-deb 只警告,不阻断 tar 本体。
    find_program(BASH_EXECUTABLE bash)
    if(BASH_EXECUTABLE)
      install(CODE "
        message(STATUS \"package-linux.sh 打 deb 到 \${CMAKE_INSTALL_PREFIX}\")
        execute_process(
          COMMAND \"${BASH_EXECUTABLE}\"
                  \"${CMAKE_CURRENT_SOURCE_DIR}/packaging/package-linux.sh\"
                  \"\${CMAKE_INSTALL_PREFIX}\" \"\${CMAKE_INSTALL_PREFIX}\"
          RESULT_VARIABLE _pkg_linux_result)
        file(REMOVE \"\${CMAKE_INSTALL_PREFIX}/LittleLaw-${PROJECT_VERSION}-linux-x86_64.tar.gz\")
        if(NOT _pkg_linux_result EQUAL 0)
          message(WARNING \"package-linux.sh 失败:\${_pkg_linux_result},staging 无 deb,tar 本体不受影响\")
        elseif(NOT EXISTS \"\${CMAKE_INSTALL_PREFIX}/LittleLaw_${PROJECT_VERSION}_amd64.deb\")
          message(WARNING \"package-linux.sh 未产出 deb(缺 dpkg-deb?),staging 无 deb\")
        endif()
      ")
    else()
      message(WARNING "找不到 bash,跳过 deb 打包")
    endif()
  endif()
endif()
