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

    component ActionButton: Button {
        id: control
        property bool primary: false
        property bool subtle: false
        leftPadding: 14
        rightPadding: 14
        implicitHeight: 38
        palette.buttonText: primary ? "white" : dialog.app.theme.text
        background: Rectangle {
            radius: height / 2
            border.color: control.visualFocus ? dialog.app.theme.text : control.subtle ? dialog.app.theme.border : "transparent"
            color: {
                const base = control.primary ? dialog.app.green : control.subtle ? dialog.app.theme.window : dialog.app.theme.button;
                if (!control.enabled) return dialog.app.theme.disabled;
                if (control.down) return Qt.darker(base, 1.15);
                if (!control.hovered) return base;
                return control.primary ? Qt.lighter(base, 1.15) : dialog.app.theme.hover;
            }
        }
    }

    function sync() {
        if (!release.version || !["ready", "available", "downloading"].includes(release.status)) {
            shownVersion = "";
            if (visible)
                close();
            return;
        }
        if (shownVersion !== release.version) {
            whatsNew.checked = false;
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
    width: Math.min(660, parent.width - 24)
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
            Image {
                source: Qt.resolvedUrl(".").toString().startsWith("file:") ? "../../../assets/videodock.svg" : "icons/videodock.svg"
                sourceSize: Qt.size(52, 52)
                Accessible.name: "VideoDock"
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
            ActionButton {
                id: whatsNew
                objectName: "whatsNew"
                subtle: true
                checkable: true
                text: checked ? qsTr("Hide changes") : qsTr("What’s new")
            }
            ActionButton {
                subtle: true
                implicitWidth: 38
                leftPadding: 0
                rightPadding: 0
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
        ScrollView {
            visible: whatsNew.checked
            Layout.fillWidth: true
            Layout.preferredHeight: Math.min(notes.implicitHeight + 24, Math.max(90, dialog.parent.height - 300))
            padding: 12
            clip: true
            contentWidth: availableWidth
            ScrollBar.horizontal.policy: ScrollBar.AlwaysOff
            background: Rectangle { radius: 12; color: dialog.app.theme.canvas }
            Label {
                id: notes
                objectName: "releaseNotes"
                width: parent.width
                wrapMode: Text.Wrap
                textFormat: Text.PlainText
                lineHeight: 1.3
                color: dialog.app.theme.text
                text: dialog.release.notes || qsTr("No description was provided for this release.")
            }
        }
        ProgressBar {
            Layout.fillWidth: true
            visible: dialog.downloading
            indeterminate: visible
        }
        RowLayout {
            Layout.fillWidth: true
            spacing: 10
            ActionButton {
                objectName: "skipVersion"
                subtle: true
                text: qsTr("Skip this version")
                onClicked: dialog.deferUpdate("update_skip")
            }
            Item { Layout.fillWidth: true }
            ActionButton {
                objectName: "remindLater"
                text: qsTr("Remind me later")
                onClicked: dialog.deferUpdate("update_later")
            }
            ActionButton {
                id: install
                objectName: "installUpdate"
                enabled: !dialog.downloading
                text: dialog.ready || dialog.downloading ? qsTr("Install update") : qsTr("Download")
                primary: true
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
