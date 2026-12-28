package dev.dioxus.main

// wry 自动生成的 Logger.kt 在同一包名下引用 BuildConfig（读取 DEBUG 标志）。
// 官方 dx 模板通过在 MainActivity.kt 中写 typealias 解决；我们把 MainActivity 放在了自己的包名下，
// 因此单独提供这个别名文件指向应用包的 BuildConfig（BuildConfig.DEBUG 会随 release/debug 构建自动变化）。
typealias BuildConfig = com.jerry.mina.BuildConfig
