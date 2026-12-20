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

add_library(llcore SHARED IMPORTED)
set_target_properties(llcore PROPERTIES IMPORTED_LOCATION "${LLCORE_SO}")

add_library(llcore_jni SHARED llcore_jni.cpp)

# C ABI 头是四端共同契约:native/llcore/include/llcore.h
# 本文件位于 native/android/app/src/main/cpp,向上五级到 native/。
target_include_directories(llcore_jni PRIVATE
    "${CMAKE_SOURCE_DIR}/../../../../../llcore/include")

target_compile_features(llcore_jni PRIVATE cxx_std_17)
target_compile_options(llcore_jni PRIVATE -Wall -Wextra -Werror)

find_library(log-lib log)
target_link_libraries(llcore_jni llcore ${log-lib})
