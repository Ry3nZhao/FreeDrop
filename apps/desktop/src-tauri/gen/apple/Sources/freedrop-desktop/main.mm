#include "bindings/bindings.h"

// IosHost.swift: hands Rust the functions it calls for UIKit work
// (see src-tauri/src/ios.rs). Must run before the app starts.
extern "C" void freedrop_ios_install(void);

int main(int argc, char * argv[]) {
	freedrop_ios_install();
	ffi::start_app();
	return 0;
}
