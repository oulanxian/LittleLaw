cmake_minimum_required(VERSION 3.16)
project(littlelaw-qt VERSION 0.1.0 LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_AUTOMOC ON)

find_package(Qt6 REQUIRED COMPONENTS Widgets)

# Rust 内核 llcore(C ABI)。默认链接 native/target/debug/libllcore.so,
# 可用 -DLLCORE_LIB=/path/to/libllcore.so 覆盖(例如 release 构建)。
get_filename_component(LL_NATIVE_DIR "${CMAKE_CURRENT_SOURCE_DIR}/.." ABSOLUTE)
set(LLCORE_LIB "${LL_NATIVE_DIR}/target/debug/libllcore.so"
    CACHE FILEPATH "Path to libllcore.so")
if(NOT EXISTS "${LLCORE_LIB}")
  message(FATAL_ERROR
    "找不到 ${LLCORE_LIB}\n"
    "先构建内核:cd ${LL_NATIVE_DIR} && cargo build -p llcore")
endif()
get_filename_component(LLCORE_LIB_DIR "${LLCORE_LIB}" DIRECTORY)

add_executable(littlelaw-qt
  src/main.cpp
  src/engine.cpp
  src/mainwindow.cpp
  src/engine.h
  src/mainwindow.h
  src/widgets.h
  src/icons.h
  src/theme.h
  src/demo.h
)
target_include_directories(littlelaw-qt PRIVATE
  src
  "${LL_NATIVE_DIR}/llcore/include"
)
target_link_libraries(littlelaw-qt PRIVATE Qt6::Widgets "${LLCORE_LIB}")
# 运行时从构建产物旁定位内核库,免装系统路径。
set_target_properties(littlelaw-qt PROPERTIES
  BUILD_RPATH "${LLCORE_LIB_DIR}"
  INSTALL_RPATH "$ORIGIN/../lib"
)
