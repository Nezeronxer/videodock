import QtQuick

QtObject {
    property string mode: "dark"
    readonly property bool dark: mode === "dark" || (mode === "system" && Qt.styleHints.colorScheme === Qt.Dark)
    readonly property color accent: dark ? "#078267" : "#08775e"
    readonly property color window: dark ? "#1a2129" : "#ffffff"
    readonly property color canvas: dark ? "#11171e" : "#f2f5f8"
    readonly property color toolbar: dark ? "#1e2731" : "#ffffff"
    readonly property color popup: dark ? "#1b242e" : "#ffffff"
    readonly property color panel: dark ? "#26313d" : "#eaf0f4"
    readonly property color list: dark ? "#141b23" : "#f2f5f8"
    readonly property color hover: dark ? "#2b3845" : "#e8f2f1"
    readonly property color selected: dark ? "#20453f" : "#d5f3e9"
    readonly property color input: dark ? "#111820" : "#f7f9fb"
    readonly property color button: dark ? "#344250" : "#e3ebef"
    readonly property color border: dark ? "#364453" : "#d6e0e6"
    readonly property color text: dark ? "#f1f6fa" : "#162735"
    readonly property color secondary: dark ? "#a8bac9" : "#526578"
    readonly property color disabled: dark ? "#8597a7" : "#697b8c"
    readonly property color placeholder: dark ? "#455667" : "#dbe3ea"
    readonly property color placeholderBase: dark ? "#283542" : "#e6edf2"
    readonly property color error: dark ? "#ff907e" : "#b93321"
    readonly property color notice: dark ? "#443a22" : "#fff2d2"
    readonly property color noticeText: dark ? "#f5d48b" : "#775614"
    readonly property color accentText: "#ffffff"
}
