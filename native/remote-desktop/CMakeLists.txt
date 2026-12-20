# LittleLaw 远控桌面管线骨架(平台无关层 + 各平台实现)。
# 独立构建,不依赖内核 Rust 构建;接入各端原生工程时以子目录引入。
cmake_minimum_required(VERSION 3.20)
project(llremote CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
if(NOT CMAKE_BUILD_TYPE)
  set(CMAKE_BUILD_TYPE RelWithDebInfo)
endif()

option(LLREMOTE_BUILD_TESTS "Build headless + platform selftests" ON)

add_library(llremote
  src/types.cpp
  src/display_map.cpp
  src/session.cpp
  src/raw_encoder.cpp
  src/vpx_encoder.cpp
  src/data_channel.cpp
  src/recording_injector.cpp
)
target_include_directories(llremote PUBLIC include)
if(UNIX)
  # vpx_encoder / XTest 运行时 dlopen,不链接 libvpx 本体。
  target_link_libraries(llremote PRIVATE ${CMAKE_DL_LIBS})
endif()
if(MSVC)
  target_compile_options(llremote PRIVATE /W4)
else()
  target_compile_options(llremote PRIVATE -Wall -Wextra)
endif()

# ---- 平台实现(一次只编一个平台的工厂,避免符号冲突) ----
if(WIN32)
  target_sources(llremote PRIVATE src/windows.cpp)
  target_link_libraries(llremote PRIVATE d3d11 dxgi)
elseif(APPLE)
  target_sources(llremote PRIVATE src/macos.cpp)
  # ScreenCaptureKit/CGEvent 实现落地时在此链接框架(当前占位)。
elseif(UNIX)
  target_sources(llremote PRIVATE src/linux_x11.cpp src/linux_wayland.cpp)
  find_package(X11)
  if(X11_FOUND AND X11_Xext_FOUND)
    # XShm 在 libXext;XTest 不作构建依赖,运行时 dlopen libXtst.so.6。
    target_compile_definitions(llremote PRIVATE
      LLREMOTE_HAVE_X11 LLREMOTE_HAVE_XSHM)
    target_link_libraries(llremote PRIVATE X11::X11 X11::Xext ${CMAKE_DL_LIBS})
    message(STATUS "llremote: X11+XShm capture enabled, XTest via dlopen")
  else()
    message(WARNING
      "llremote: X11/Xext dev libraries not found; Linux pipeline will be "
      "a stub that reports the reason (install libx11-dev libxext-dev)")
  endif()
endif()

if(LLREMOTE_BUILD_TESTS)
  enable_testing()
  add_executable(llremote_selftest tests/selftest.cpp)
  target_link_libraries(llremote_selftest PRIVATE llremote)
  add_test(NAME llremote_selftest COMMAND llremote_selftest)

  if(UNIX AND NOT APPLE)
    add_executable(llremote_x11_selftest tests/x11_selftest.cpp)
    target_link_libraries(llremote_x11_selftest PRIVATE llremote)
    if(X11_FOUND AND X11_Xext_FOUND)
      target_compile_definitions(llremote_x11_selftest PRIVATE LLREMOTE_HAVE_X11)
    endif()
    add_test(NAME llremote_x11_selftest COMMAND llremote_x11_selftest)
    set_tests_properties(llremote_x11_selftest PROPERTIES SKIP_RETURN_CODE 77)
  endif()
endif()
