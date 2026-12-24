// C functions of the Rust library (src-tauri/src/ios.rs) that the Swift code calls.
// Bridging header of the app target (SWIFT_OBJC_BRIDGING_HEADER in project.yml).
#pragma once

#include <stddef.h>
#include <stdint.h>

/// Installs the function Rust calls for UIKit work, and the one that frees its results.
void freedrop_ios_set_host(char *(*call)(const char *kind, const char *payload), void (*release)(char *text));

/// Reports app life-cycle and clipboard news to Rust.
void freedrop_ios_event(const char *kind, const char *payload);

/// The PNG behind a clipboard offer; blocks. Free the result with freedrop_ios_free_bytes.
uint8_t *freedrop_ios_clipboard_image(const char *token, size_t *len);
void freedrop_ios_free_bytes(uint8_t *bytes, size_t len);
