pragma ComponentBehavior: Bound
import QtQuick
import QtQuick.Controls
import QtQuick.Controls.impl
import QtQuick.Layouts

AppDialog {
    id: dialog
    readonly property var release: app.state.update || ({})
    readonly property bool downloading: release.status === "downloading"
    readonly property bool ready: release.status === "ready" && app.settings.autoUpdate === true && app.state.capabilities?.auto_update === true
    property string shownVersion: ""

    function sync() {
        if (!release.version || !["ready", "available", "downloading"].includes(release.status)) {
            shownVersion = "";
            if (visible)
                close();
            return;
        }
        if (shownVersion !== release.version) {
            shownVersion = release.version;
            open();
        }
    }

    function deferUpdate(command) {
        if (!app.send({action: "app", command: command, version: release.version}).error)
            close();
    }

    objectName: "updateDialog"
    anchors.centerIn: parent
    modal: true
    width: Math.min(630, parent.width - 24)
    padding: 24
    closePolicy: Popup.CloseOnEscape
    onRejected: deferUpdate("update_later")
    enter: Transition {
        NumberAnimation { property: "scale"; from: 0.91; to: 1; duration: dialog.app.motionEnabled ? 115 : 0; easing.type: Easing.OutBack }
        NumberAnimation { property: "opacity"; from: 0; to: 1; duration: dialog.app.motionEnabled ? 55 : 0 }
    }

    contentItem: ColumnLayout {
        spacing: 16
        RowLayout {
            spacing: 14
            Rectangle {
                implicitWidth: 50
                implicitHeight: 50
                radius: 14
                color: dialog.app.green
                IconImage {
                    anchors.centerIn: parent
                    source: "icons/update.svg"
                    sourceSize: Qt.size(32, 32)
                    color: "white"
                }
            }
            ColumnLayout {
                spacing: 3
                Label {
                    text: qsTr("New version available")
                    color: dialog.app.theme.secondary
                    font.pixelSize: 14
                }
                Label {
                    text: "VideoDock " + (dialog.release.version || "")
                    color: dialog.app.theme.text
                    font.pixelSize: 23
                    font.bold: true
                }
            }
            Item { Layout.fillWidth: true }
            Button {
                flat: true
                text: qsTr("What’s new")
                onClicked: Qt.openUrlExternally("https://github.com/Nezeronxer/videodock/releases/tag/v" + dialog.release.version)
            }
            ToolButton {
                icon.source: "icons/close.svg"
                icon.color: dialog.app.theme.secondary
                Accessible.name: qsTr("Close")
                onClicked: dialog.deferUpdate("update_later")
            }
        }
        Label {
            Layout.fillWidth: true
            wrapMode: Text.WordWrap
            font.pixelSize: 15
            lineHeight: 1.2
            color: dialog.app.theme.text
            text: dialog.downloading ? qsTr("Downloading the update… You can keep working.")
                : dialog.ready ? qsTr("The update is ready. Install now or get a reminder tomorrow.")
                : qsTr("Download the new version from the VideoDock releases page.")
        }
        ProgressBar {
            Layout.fillWidth: true
            visible: dialog.downloading
            indeterminate: visible
        }
        RowLayout {
            Layout.fillWidth: true
            spacing: 10
            Button {
                objectName: "skipVersion"
                flat: true
                text: qsTr("Skip this version")
                onClicked: dialog.deferUpdate("update_skip")
            }
            Item { Layout.fillWidth: true }
            Button {
                objectName: "remindLater"
                text: qsTr("Remind me later")
                onClicked: dialog.deferUpdate("update_later")
            }
            Button {
                id: install
                objectName: "installUpdate"
                enabled: !dialog.downloading
                text: dialog.ready || dialog.downloading ? qsTr("Install update") : qsTr("Download")
                palette.buttonText: "white"
                palette.highlightedText: "white"
                background: Rectangle {
                    radius: 6
                    color: install.down ? Qt.darker(dialog.app.green) : install.hovered ? Qt.lighter(dialog.app.green, 1.15) : dialog.app.green
                    border.color: install.visualFocus ? dialog.app.theme.text : "transparent"
                }
                onClicked: {
                    dialog.close();
                    if (dialog.ready) {
                        dialog.app.installVersion = dialog.release.version;
                        dialog.app.requestQuit();
                    } else
                        Qt.openUrlExternally("https://github.com/Nezeronxer/videodock/releases/tag/v" + dialog.release.version);
                }
            }
        }
    }
}
