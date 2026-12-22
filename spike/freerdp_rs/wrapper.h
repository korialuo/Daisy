/*
 * bindgen 的入口头文件。
 *
 * 只包含验证所需的头，范围刻意收窄——S1-7 的目标是证明
 * 「bindgen 能生成、静态库能链接、FFI 能调用」，不是一次性生成全量绑定。
 * 全量封装留到 S8 的 daisy-rdp crate。
 */

#pragma once

#include <freerdp/freerdp.h>
#include <freerdp/settings.h>
#include <freerdp/version.h>
