# Nayuta fcitx5 addon.
#
# Builds `nayuta.so` (the fcitx5 addon module) against the Rust static library
# `libnayuta_client_ffi.a` and installs the addon definition + input method definition.
#
#   cmake -S frontends/fcitx5 -B frontends/fcitx5/build -DCMAKE_BUILD_TYPE=Release
#   cmake --build frontends/fcitx5/build -j
#   sudo cmake --install frontends/fcitx5/build
#
# The fcitx5 loader looks for "<Library value>.so" verbatim (no `lib` prefix is added), so the
# module is built as `nayuta.so` and `data/nayuta.conf` says `Library=nayuta`.

cmake_minimum_required(VERSION 3.20)
project(nayuta-fcitx5 LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

if(NOT CMAKE_BUILD_TYPE AND NOT CMAKE_CONFIGURATION_TYPES)
  set(CMAKE_BUILD_TYPE RelWithDebInfo CACHE STRING "Build type" FORCE)
endif()

find_package(PkgConfig REQUIRED)
pkg_check_modules(Fcitx5Core REQUIRED IMPORTED_TARGET Fcitx5Core)
find_package(Threads REQUIRED)

# The addon uses a few APIs that arrived in later 5.1.x releases (CandidateWord::setComment in
# 5.1.9, FCITX_ADDON_FACTORY_V2 in 5.1.12). fcitx5 exports no version header, so derive a compile
# time gate from pkg-config and let the source pick the oldest-compatible code path.
set(FCITX5_CORE_VERSION "${Fcitx5Core_VERSION}")
if(NOT FCITX5_CORE_VERSION)
  pkg_get_variable(FCITX5_CORE_VERSION Fcitx5Core modversion)
endif()
if(NOT FCITX5_CORE_VERSION)
  message(FATAL_ERROR "cannot determine the fcitx5 version (pkg-config --modversion Fcitx5Core)")
endif()
message(STATUS "Building against fcitx5 ${FCITX5_CORE_VERSION}")

string(REPLACE "." ";" _fcitx5_version_parts "${FCITX5_CORE_VERSION}")
list(LENGTH _fcitx5_version_parts _fcitx5_version_count)
list(GET _fcitx5_version_parts 0 FCITX5_VERSION_MAJOR)
set(FCITX5_VERSION_MINOR 0)
set(FCITX5_VERSION_PATCH 0)
if(_fcitx5_version_count GREATER 1)
  list(GET _fcitx5_version_parts 1 FCITX5_VERSION_MINOR)
endif()
if(_fcitx5_version_count GREATER 2)
  list(GET _fcitx5_version_parts 2 _fcitx5_version_patch_raw)
  # Strip anything after the digits, as in "5.1.10-beta" or a distributor suffix.
  string(REGEX REPLACE "[^0-9].*$" "" FCITX5_VERSION_PATCH "${_fcitx5_version_patch_raw}")
  if(NOT FCITX5_VERSION_PATCH MATCHES "^[0-9]+$")
    set(FCITX5_VERSION_PATCH 0)
  endif()
endif()

set(NAYUTA_SOURCE_DIR "${CMAKE_CURRENT_SOURCE_DIR}")
set(NAYUTA_TARGET_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../../target")
set(NAYUTA_FFI_INCLUDE_DIR
    "${CMAKE_CURRENT_SOURCE_DIR}/../../crates/nayuta-client-ffi/include"
    CACHE PATH "Directory containing nayuta_client.h")

# Path of the Rust static library, overridable with -DNAYUTA_FFI_LIB=...; otherwise the release
# artifact is preferred and the debug artifact is the fallback.
set(NAYUTA_FFI_LIB "" CACHE FILEPATH "Path to libnayuta_client_ffi.a")
if(NOT NAYUTA_FFI_LIB)
  foreach(_profile release debug)
    if(EXISTS "${NAYUTA_TARGET_DIR}/${_profile}/libnayuta_client_ffi.a")
      set(NAYUTA_FFI_LIB "${NAYUTA_TARGET_DIR}/${_profile}/libnayuta_client_ffi.a")
      break()
    endif()
  endforeach()
endif()
if(NOT NAYUTA_FFI_LIB OR NOT EXISTS "${NAYUTA_FFI_LIB}")
  message(FATAL_ERROR
    "libnayuta_client_ffi.a not found (looked in ${NAYUTA_TARGET_DIR}/{release,debug}).\n"
    "Build it with `cargo build --release -p nayuta-client-ffi` or pass "
    "-DNAYUTA_FFI_LIB=/path/to/libnayuta_client_ffi.a")
endif()

if(NOT EXISTS "${NAYUTA_FFI_INCLUDE_DIR}/nayuta_client.h")
  message(FATAL_ERROR "nayuta_client.h not found in ${NAYUTA_FFI_INCLUDE_DIR}")
endif()

add_library(nayuta MODULE src/nayuta_fcitx5.cpp)

target_include_directories(nayuta PRIVATE "${NAYUTA_FFI_INCLUDE_DIR}")
target_compile_definitions(nayuta PRIVATE
  FCITX5_VERSION_MAJOR=${FCITX5_VERSION_MAJOR}
  FCITX5_VERSION_MINOR=${FCITX5_VERSION_MINOR}
  FCITX5_VERSION_PATCH=${FCITX5_VERSION_PATCH}
)
target_link_libraries(nayuta PRIVATE
  PkgConfig::Fcitx5Core
  "${NAYUTA_FFI_LIB}"
  Threads::Threads
  ${CMAKE_DL_LIBS}
  m
)

set_target_properties(nayuta PROPERTIES
  PREFIX ""
  OUTPUT_NAME "nayuta"
  CXX_VISIBILITY_PRESET default
  POSITION_INDEPENDENT_CODE ON
)

# Install destinations. fcitx5 puts addons under the library directory (Arch/Fedora:
# <prefix>/lib/fcitx5, Debian/Ubuntu: <prefix>/lib/<multiarch>/fcitx5) and the definitions in
# <prefix>/share/fcitx5/{addon,inputmethod}; both are overridable for custom prefixes.
#
# The addon directory must match the one fcitx5 itself loads modules from, otherwise the addon
# definition resolves but the module is never found, so it is derived from pkg-config's libdir
# rather than hard-coded to <prefix>/lib.
pkg_get_variable(FCITX5_PREFIX Fcitx5Core prefix)
if(NOT FCITX5_PREFIX)
  set(FCITX5_PREFIX "/usr")
endif()
pkg_get_variable(FCITX5_LIBDIR Fcitx5Core libdir)
if(NOT FCITX5_LIBDIR)
  set(FCITX5_LIBDIR "${FCITX5_PREFIX}/lib")
endif()
set(FCITX5_ADDON_DIR "${FCITX5_LIBDIR}/fcitx5"
    CACHE PATH "fcitx5 addon module directory")
set(FCITX5_DATA_DIR "${FCITX5_PREFIX}/share/fcitx5"
    CACHE PATH "fcitx5 data directory")

install(TARGETS nayuta LIBRARY DESTINATION "${FCITX5_ADDON_DIR}")
install(FILES data/nayuta.conf DESTINATION "${FCITX5_DATA_DIR}/addon")
install(FILES data/inputmethod/nayuta.conf
        DESTINATION "${FCITX5_DATA_DIR}/inputmethod")
