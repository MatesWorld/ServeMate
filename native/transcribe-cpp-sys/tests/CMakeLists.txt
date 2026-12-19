# ServerMate's own list: only the test that came with the Parakeet vocabulary
# change (see PATCH.md). The crate's Cargo build never builds tests.
add_executable(transcribe_parakeet_vocabulary_unit parakeet_vocabulary_unit.cpp)
target_link_libraries(transcribe_parakeet_vocabulary_unit PRIVATE transcribe ggml)
target_include_directories(transcribe_parakeet_vocabulary_unit PRIVATE ${CMAKE_SOURCE_DIR}/src)
add_test(NAME transcribe_parakeet_vocabulary_unit COMMAND transcribe_parakeet_vocabulary_unit)
