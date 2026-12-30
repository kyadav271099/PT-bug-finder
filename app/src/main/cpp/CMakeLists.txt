cmake_minimum_required(VERSION 3.22.1)
project(ptbugfinder_cpp LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

# Enforce 16 KB ELF segment alignment required by Android 15/16/17 devices.
set(PTBF_PAGE_ALIGN_FLAGS
    -Wl,-z,max-page-size=16384
    -Wl,-z,common-page-size=16384
)

# Resolve NDK glslc binary across Linux, macOS, and Windows host toolchains.
set(GLSLC_HINTS)
if(DEFINED ANDROID_NDK AND NOT "${ANDROID_NDK}" STREQUAL "")
    foreach(HOST_TAG linux-x86_64 darwin-arm64 darwin-x86_64 windows-x86_64)
        list(APPEND GLSLC_HINTS "${ANDROID_NDK}/shader-tools/${HOST_TAG}")
    endforeach()
endif()
if(DEFINED CMAKE_ANDROID_NDK AND NOT "${CMAKE_ANDROID_NDK}" STREQUAL "")
    foreach(HOST_TAG linux-x86_64 darwin-arm64 darwin-x86_64 windows-x86_64)
        list(APPEND GLSLC_HINTS "${CMAKE_ANDROID_NDK}/shader-tools/${HOST_TAG}")
    endforeach()
endif()

find_program(GLSLC_EXECUTABLE
    NAMES glslc glslc.exe
    HINTS ${GLSLC_HINTS}
    REQUIRED
)

set(SHADER_SRC_DIR "${CMAKE_CURRENT_SOURCE_DIR}/shaders")
set(SHADER_OUT_DIR "${CMAKE_CURRENT_BINARY_DIR}/generated_shaders")
file(MAKE_DIRECTORY "${SHADER_OUT_DIR}")

set(SHADER_SOURCES
    slice.vert
    slice.frag
    line.vert
    line.frag
    text.vert
    text.frag
)

set(GENERATED_SHADER_HEADERS)
foreach(SHADER_FILE ${SHADER_SOURCES})
    set(SHADER_INPUT "${SHADER_SRC_DIR}/${SHADER_FILE}")
    set(SPV_OUTPUT "${SHADER_OUT_DIR}/${SHADER_FILE}.spv")
    set(HPP_OUTPUT "${SHADER_OUT_DIR}/${SHADER_FILE}.spv.hpp")

    string(REPLACE "." "_" SYMBOL_RAW "${SHADER_FILE}")
    string(TOUPPER "${SYMBOL_RAW}" SYMBOL_UPPER)
    set(SYMBOL_NAME "k${SYMBOL_UPPER}_SPV")

    add_custom_command(
        OUTPUT "${SPV_OUTPUT}"
        COMMAND "${GLSLC_EXECUTABLE}"
            --target-env=vulkan1.1
            -O
            "${SHADER_INPUT}"
            -o "${SPV_OUTPUT}"
        DEPENDS "${SHADER_INPUT}"
        COMMENT "Compiling GLSL 450 Vulkan shader ${SHADER_FILE} -> SPIR-V"
        VERBATIM
    )

    add_custom_command(
        OUTPUT "${HPP_OUTPUT}"
        COMMAND "${CMAKE_COMMAND}"
            -DINPUT_SPV=${SPV_OUTPUT}
            -DOUTPUT_HPP=${HPP_OUTPUT}
            -DSYMBOL_NAME=${SYMBOL_NAME}
            -P "${CMAKE_CURRENT_SOURCE_DIR}/cmake/embed_spv.cmake"
        DEPENDS "${SPV_OUTPUT}" "${CMAKE_CURRENT_SOURCE_DIR}/cmake/embed_spv.cmake"
        COMMENT "Embedding SPIR-V header ${SHADER_FILE}.spv.hpp"
        VERBATIM
    )

    list(APPEND GENERATED_SHADER_HEADERS "${HPP_OUTPUT}")
endforeach()

add_custom_target(ptbugfinder_shaders DEPENDS ${GENERATED_SHADER_HEADERS})

add_library(ptbugfinder_cpp SHARED
    adpf_arr_manager.cpp
    jni_renderer_bridge.cpp
    timeline_controller.cpp
    vk_context.cpp
    vk_loader.cpp
    vk_renderer.cpp
)

add_dependencies(ptbugfinder_cpp ptbugfinder_shaders)

target_include_directories(ptbugfinder_cpp
    PRIVATE
        "${CMAKE_CURRENT_SOURCE_DIR}"
        "${SHADER_OUT_DIR}"
)

target_compile_options(ptbugfinder_cpp
    PRIVATE
        -Wall
        -Wextra
        -Wpedantic
        -fvisibility=hidden
        -fvisibility-inlines-hidden
        -ffunction-sections
        -fdata-sections
        -fexceptions
        -frtti
        $<$<CONFIG:Release>:-O3 -flto>
        $<$<CONFIG:Debug>:-O1 -g>
)

if(ANDROID_ABI STREQUAL "arm64-v8a")
    target_compile_options(ptbugfinder_cpp PRIVATE -march=armv8-a+simd)
endif()

target_link_options(ptbugfinder_cpp
    PRIVATE
        -Wl,--gc-sections
        ${PTBF_PAGE_ALIGN_FLAGS}
        $<$<CONFIG:Release>:-flto>
)

# Dynamic Vulkan loading via dlopen("libvulkan.so") — ZERO GLESv3 or EGL linkage.
target_link_libraries(ptbugfinder_cpp
    PRIVATE
        android
        log
        z
        m
        ${CMAKE_DL_LIBS}
)
