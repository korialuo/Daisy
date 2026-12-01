//! 最小复现：只调 macOS File Promise 的 install_deferred，用来定位空指针崩溃。
//!
//! 跑：`cargo run -p daisy-app --example promise_probe`

#[cfg(target_os = "macos")]
#[path = "../src/deferred_clipboard_mac.rs"]
#[allow(dead_code)] // 探针只用 install_deferred，其余入口是给正式代码用的
mod deferred_clipboard_mac;

#[cfg(target_os = "macos")]
use std::sync::Arc;

#[cfg(target_os = "macos")]
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
	static kCFRunLoopDefaultMode: *const std::ffi::c_void;
	fn CFRunLoopRunInMode(
		mode: *const std::ffi::c_void,
		seconds: f64,
		return_after_source_handled: bool,
	) -> i32;
}

#[cfg(target_os = "macos")]
struct MockSource;

#[cfg(target_os = "macos")]
impl deferred_clipboard_mac::ChunkSource for MockSource {
	fn read(&self, _index: u32, _offset: u64, len: u32) -> Result<Vec<u8>, String> {
		Ok(vec![7u8; len as usize])
	}
}

#[cfg(target_os = "macos")]
fn dump_pasteboard(tag: &str) {
	use objc2_app_kit::NSPasteboard;
	use objc2_foundation::NSString;

	let pb = NSPasteboard::generalPasteboard();
	println!("[{tag}] changeCount = {}", pb.changeCount());
	let types = pb.types();
	match &types {
		Some(types) => {
			let list: Vec<String> = types.iter().map(|s| s.to_string()).collect();
			println!("[{tag}] types = {list:?}");
		},
		None => println!("[{tag}] types = None（剪贴板为空）"),
	}
	// 注意：这里必须是类型的**实际字符串值**，不是常量名。
	for name in [
		"public.file-url",
		"Apple files promise pasteboard type",
		"com.apple.pasteboard.promised-file-name",
		"com.apple.pasteboard.promised-file-content-type",
		"public.utf8-plain-text",
	] {
		let key = NSString::from_str(name);
		println!(
			"[{tag}] {name} = {:?}",
			pb.stringForType(&key).map(|s| s.to_string())
		);
	}
}

fn main() {
	#[cfg(target_os = "macos")]
	{
		println!("STEP 1: before install_deferred");
		dump_pasteboard("before");
		let files = vec![daisy_rdp::RemoteFileMeta {
			name: "probe.txt".to_string(),
			size: 4096,
		}];
		match deferred_clipboard_mac::install_deferred(files, Arc::new(MockSource)) {
			Ok(change) => println!("STEP 2: install ok change={change}"),
			Err(error) => println!("STEP 2: install err {error}"),
		}
		println!("STEP 3: after install_deferred");
		dump_pasteboard("after");
		std::thread::sleep(std::time::Duration::from_millis(500));
		println!("STEP 4: 挂住 120 秒并跑 runloop 供外部接收…");
		// 关键：必须跑 runloop。AppKit 是把 `writePromiseToURL` 派发到主线程
		// 队列上的，主线程 sleep 的话永远不会被调用（实测 25 秒无回调）。
		unsafe {
			let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
			while std::time::Instant::now() < deadline {
				CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.1, false);
			}
		}
		println!("STEP 5: done");
	}
	#[cfg(not(target_os = "macos"))]
	println!("skip: macos only");
}
