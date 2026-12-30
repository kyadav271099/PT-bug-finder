# Cross-platform CMake script converting a compiled SPIR-V binary into a C++20
# header containing an aligned `uint32_t` byte-word array. Zero external tools required.
if(NOT DEFINED INPUT_SPV OR NOT DEFINED OUTPUT_HPP OR NOT DEFINED SYMBOL_NAME)
    message(FATAL_ERROR "embed_spv.cmake requires INPUT_SPV, OUTPUT_HPP, and SYMBOL_NAME")
endif()

file(READ "${INPUT_SPV}" SPV_HEX HEX)
string(LENGTH "${SPV_HEX}" HEX_LEN)
math(EXPR WORD_COUNT "${HEX_LEN} / 8")
math(EXPR REMAINDER "${HEX_LEN} % 8")
if(NOT REMAINDER EQUAL 0)
    message(FATAL_ERROR "SPIR-V binary '${INPUT_SPV}' length is not 4-byte aligned")
endif()

# Convert little-endian byte stream hex pairs into 0xWWXXYYZZ uint32_t words.
string(REGEX REPLACE "([0-9a-f][0-9a-f])([0-9a-f][0-9a-f])([0-9a-f][0-9a-f])([0-9a-f][0-9a-f])"
       "0x\\4\\3\\2\\1u," WORDS_CSV "${SPV_HEX}")

get_filename_component(OUT_DIR "${OUTPUT_HPP}" DIRECTORY)
file(MAKE_DIRECTORY "${OUT_DIR}")

file(WRITE "${OUTPUT_HPP}"
"#pragma once
// Auto-generated from SPIR-V by cmake/embed_spv.cmake. Do not edit manually.
#include <array>
#include <cstdint>

namespace ptbugfinder::shaders {

inline constexpr std::array<std::uint32_t, ${WORD_COUNT}> ${SYMBOL_NAME} = {
    ${WORDS_CSV}
};

} // namespace ptbugfinder::shaders
")
