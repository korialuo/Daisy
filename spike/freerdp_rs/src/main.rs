//! S1-7：验证 Rust 侧能否通过 bindgen 调用 FreeRDP 静态库。
//!
//! 验证范围刻意收窄：
//!   1. bindgen 能从头文件生成可用绑定
//!   2. Rust 静态链接 FreeRDP 不报缺失符号
//!   3. 跨 FFI 边界传递不透明指针（rdpSettings）的分配与释放正常
//!
//! 不做网络连接——那属于 S1-6，需要真实 Windows 主机。
//!
//! ## 关于 Windows 交叉 check
//!
//! bindgen 需要按目标平台解析系统头文件，macOS 上没有 Windows SDK，
//! 因此 `cargo check --target x86_64-pc-windows-msvc` 只做语法/类型检查，
//! 不生成绑定、不实跑 FFI（见 build.rs 的说明）。

/// 只在 macOS（宿主平台）编译：真正跑绑定与 FFI。
///
/// bindgen 生成的是 C 风格命名（`BOOL` / `BYTE` / `WCHAR` / `SYSTEMTIME` …），必然触发一批
/// Rust 侧风格 lint。这里把放行范围**限制在本模块内**，而不是在 crate 级别全局关掉 lint。
/// S8 的 `daisy-rdp` 应采用同样做法：把 FFI 绑定隔离进独立模块。
#[cfg(target_os = "macos")]
#[allow(
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    dead_code,
    clippy::upper_case_acronyms
)]
mod host {
    use std::ffi::CStr;

    include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

    pub fn run() {
        println!("== bindgen 生成的绑定 ==");
        println!("rdpSettings 大小 : {} bytes", size_of::<rdpSettings>());

        unsafe {
            // 1) 常量字符串返回：验证基本符号解析与 CStr 转换
            let ptr = freerdp_get_version_string();
            assert!(!ptr.is_null(), "freerdp_get_version_string 返回空指针");
            let version = CStr::from_ptr(ptr).to_string_lossy().into_owned();
            println!("FreeRDP version : {version}");

            // 2) 输出参数：验证指针写出
            let (mut major, mut minor, mut revision) = (0i32, 0i32, 0i32);
            freerdp_get_version(&mut major, &mut minor, &mut revision);
            println!("version number  : {major}.{minor}.{revision}");

            // 3) 不透明指针的分配与释放：这是 FFI 封装的核心模式
            let settings = freerdp_settings_new(0);
            assert!(!settings.is_null(), "freerdp_settings_new 返回空指针");
            println!("settings ptr    : {settings:p}");
            freerdp_settings_free(settings);
            println!("settings 已释放");
        }

        println!("OK: bindgen 绑定、静态链接、FFI 调用全部正常");
    }
}

fn main() {
    #[cfg(target_os = "macos")]
    host::run();

    #[cfg(not(target_os = "macos"))]
    println!(
        "交叉 check 模式：未生成绑定，也未实跑 FFI。\n\
         bindgen 需要目标平台的系统头文件（Windows SDK），macOS 上不具备。\n\
         本 crate 的 Windows 兼容性将在 S11 的 Windows 机器上验证。"
    );
}
