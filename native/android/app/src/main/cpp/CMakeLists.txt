cmake_minimum_required(VERSION 3.22.1)
project(llcore_jni CXX)

# 预编译 libllcore.so 由 build.sh 用 cargo-ndk 产出到
# app/src/main/jniLibs/<abi>/libllcore.so(不入库)。
# 缺失时在此直接报错并说明生成方式,而不是让链接器报晦涩错误。
set(LLCORE_SO "${CMAKE_SOURCE_DIR}/../jniLibs/${ANDROID_ABI}/libllcore.so")
if(NOT EXISTS "${LLCORE_SO}")
    message(FATAL_ERROR
        "找不到 ${LLCORE_SO}\n"
        "先在 native/android 目录执行 ./build.sh --core-only "
        "用 cargo-ndk 构建 llcore,或手动把对应 ABI 的 libllcore.so 放到该路径。")
endif()

# 不能用 IMPORTED_LOCATION 绝对路径链接:Rust cdylib 产物没有
# SONAME,链接器会把命令行上的绝对路径原样写进 llcore_jni 的
# DT_NEEDED(如 /home/runner/.../jniLibs/arm64-v8a/libllcore.so),
# APK 里明明有对应 ABI 的 .so,真机 dlopen 仍按构建机路径找库
# 而失败(code=-100 实测根因)。改用 -L + -l:libllcore.so,
# DT_NEEDED 只记文件名,运行时在 APK 的 lib/<abi>/ 里命中。
# build.sh 另给 libllcore.so 本身打 SONAME,双保险。
get_filename_component(LLCORE_SO_DIR "${LLCORE_SO}" DIRECTORY)

add_library(llcore_jni SHARED llcore_jni.cpp llrtc_jni.cpp)
target_link_directories(llcore_jni PRIVATE "${LLCORE_SO_DIR}")

# C ABI 头是四端共同契约:native/llcore/include/llcore.h
# 本文件位于 native/android/app/src/main/cpp,向上五级到 native/。
target_include_directories(llcore_jni PRIVATE
    "${CMAKE_SOURCE_DIR}/../../../../../llcore/include"
    "${CMAKE_SOURCE_DIR}/../../../../../llwebrtc/include")

target_compile_features(llcore_jni PRIVATE cxx_std_17)
target_compile_options(llcore_jni PRIVATE -Wall -Wextra -Werror)

find_library(log-lib log)
target_link_libraries(llcore_jni PRIVATE "-l:libllcore.so" ${log-lib})

# llwebrtc(WebRTC PeerConnection,3.1.0):build.sh 用
# cargo-ndk 产出 libllwebrtc.so 到 jniLibs/<abi>/,SONAME
# 已打,与 llcore 同法 -l: 记文件名。缺失时不挡构建:
# llrtc_jni.cpp 编为不可用桩,运行时远控如实失败(无 JPEG
# 回退)、通话回退帧通道
# (先跑 ./build.sh --core-only 产出真库)。
set(LLWEBRTC_SO "${CMAKE_SOURCE_DIR}/../jniLibs/${ANDROID_ABI}/libllwebrtc.so")
if(EXISTS "${LLWEBRTC_SO}")
    target_compile_definitions(llcore_jni PRIVATE LL_HAVE_LLWEBRTC=1)
    target_link_libraries(llcore_jni PRIVATE "-l:libllwebrtc.so")
    message(STATUS "llwebrtc 已链接:${LLWEBRTC_SO}")
else()
    message(WARNING
        "缺 ${LLWEBRTC_SO}:WebRTC 桥编为不可用桩,远控将如实"
        "失败(无 JPEG 回退)、通话回退帧通道。先执行 ./build.sh --core-only。")
endif()
