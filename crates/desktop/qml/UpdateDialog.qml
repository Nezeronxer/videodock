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
            if (visible)
                close();
            return;
        }
        if (shownVersion !== release.version) {
            shownVersion = release.version;
            open();
        }
    }

    objectName: "updateDialog"
    anchors.centerIn: parent
    modal: true
    width: Math.min(460, parent.width - 24)
    padding: 24
    closePolicy: Popup.CloseOnEscape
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
            ToolButton {
                icon.source: "icons/close.svg"
                icon.color: dialog.app.theme.secondary
                Accessible.name: qsTr("Close")
                onClicked: dialog.close()
            }
        }
        Label {
            Layout.fillWidth: true
            wrapMode: Text.WordWrap
            font.pixelSize: 15
            lineHeight: 1.2
            color: dialog.app.theme.text
            text: dialog.downloading ? qsTr("Downloading the update… You can keep working.")
                : dialog.ready ? qsTr("The update is ready. It will install when you quit VideoDock.")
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
                flat: true
                text: qsTr("What’s new")
                onClicked: Qt.openUrlExternally("https://github.com/Nezeronxer/videodock/releases/tag/v" + dialog.release.version)
            }
            Item { Layout.fillWidth: true }
            Button {
                text: qsTr("Remind me later")
                onClicked: dialog.close()
            }
            Button {
                id: install
                visible: !dialog.downloading
                text: dialog.ready ? qsTr("Install now") : qsTr("Download")
                palette.buttonText: "white"
                palette.highlightedText: "white"
                background: Rectangle {
                    radius: 6
                    color: install.down ? Qt.darker(dialog.app.green) : install.hovered ? Qt.lighter(dialog.app.green, 1.15) : dialog.app.green
                    border.color: install.visualFocus ? dialog.app.theme.text : "transparent"
                }
                onClicked: {
                    dialog.close();
                    if (dialog.ready)
                        dialog.app.requestQuit();
                    else
                        Qt.openUrlExternally("https://github.com/Nezeronxer/videodock/releases/tag/v" + dialog.release.version);
                }
            }
        }
    }
}
