// 取某个进程主窗口的 CGWindowID，配合 `screencapture -l` 精确截图。
//
// 为什么需要：`screencapture -x` 是整屏截图，会把桌面上的其它窗口、文件名一起拍进去；
// 而 macOS 没有命令行开关能只截「当前应用」。这里用 CGWindowListCopyWindowInfo
// 按 owner 名字找 layer 0 的普通窗口，拿到 ID 后交给 screencapture。
//
// 用法：
//   swift scripts/win-id.swift Daisy          # 打印窗口 ID
//   screencapture -x -o -l<ID> out.png        # -o 表示不要系统阴影（背景透明）
//
// 只依赖系统自带的 Swift，不需要装 pyobjc / Quartz。

import CoreGraphics
import Foundation

let owner = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "Daisy"
guard let list = CGWindowListCopyWindowInfo(
    [.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID
) as? [[String: Any]] else {
    exit(1)
}

// 同一进程可能有多个窗口（对话框、独立视口），按屏幕上的顺序输出，
// 第一个通常是主窗口。用尺寸过滤掉工具提示一类的小窗。
for info in list {
    guard let name = info[kCGWindowOwnerName as String] as? String, name == owner,
          let layer = info[kCGWindowLayer as String] as? Int, layer == 0,
          let number = info[kCGWindowNumber as String] as? Int,
          let bounds = info[kCGWindowBounds as String] as? [String: Any],
          let height = bounds["Height"] as? Double, height > 200,
          let width = bounds["Width"] as? Double, width > 300
    else { continue }
    print(number)
}
