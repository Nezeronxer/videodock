import QtQuick
import QtQuick.Controls
import QtTest
import "../qml"

Page {
    id: host
    width: 640
    height: 480
    visible: true
    property var snapshot: ({})
    property var settings: ({autoUpdate: true})
    property UiTheme theme: UiTheme {}
    property color green: theme.accent
    property bool motionEnabled: false
    property string result: ""
    function dispatch(request) {
        result = request.command + ":" + request.version;
        return {};
    }
    UpdateDialog { id: popup; app: ({send: host.dispatch, installVersion: "", requestQuit: function() {host.result = "install:" + this.installVersion;}, state: host.snapshot, settings: host.settings, theme: host.theme, green: host.green, motionEnabled: false, palette: host.palette}) }

    TestCase {
        name: "UpdateDialog"
        when: windowShown

        function publish(version, status) {
            host.snapshot = {update: {version, status}, capabilities: {auto_update: true}};
            popup.sync();
        }

        function test_choices() {
            for (const [id, command] of [["skipVersion","update_skip"], ["remindLater","update_later"], ["installUpdate","install"]]) {
                publish("1.4.0", "ready");
                tryCompare(popup, "opened", true);
                const button = findChild(popup.contentItem, id);
                verify(button.visible && button.enabled);
                mouseClick(button);
                compare(host.result, command + ":1.4.0");
                tryCompare(popup, "visible", false);
                publish("1.4.0", "rejected");
            }
        }

        function test_onePopupPerRelease() {
            popup.sync();
            verify(!popup.visible);
            publish("1.2.3", "downloading");
            tryCompare(popup, "visible", true);
            verify(popup.downloading);
            popup.close();
            tryCompare(popup, "visible", false);
            publish("1.2.3", "ready");
            verify(!popup.visible);
            publish("1.2.4", "ready");
            tryCompare(popup, "visible", true);
            verify(popup.ready);
            publish("1.2.4", "rejected");
            tryCompare(popup, "visible", false);
        }

        function test_releaseNotesToggle() {
            const previousSnapshot = host.snapshot;
            try {
                host.snapshot = {update: {version: "1.5.0", status: "ready", notes: "Updated downloads"}, capabilities: {auto_update: true}};
                popup.sync();
                tryCompare(popup, "visible", true);
                const whatsNew = findChild(popup.contentItem, "whatsNew");
                const releaseNotes = findChild(popup.contentItem, "releaseNotes");
                mouseClick(whatsNew);
                verify(releaseNotes.visible);
                compare(releaseNotes.text, "Updated downloads");
                mouseClick(whatsNew);
                verify(!releaseNotes.visible);
            } finally {
                host.snapshot = previousSnapshot;
                popup.sync();
            }
        }
    }
}
