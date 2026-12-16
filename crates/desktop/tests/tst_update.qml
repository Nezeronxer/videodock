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
    UpdateDialog { id: popup; app: ({state: host.snapshot, settings: host.settings, theme: host.theme, green: host.green, motionEnabled: false, palette: host.palette}) }

    TestCase {
        name: "UpdateDialog"
        when: windowShown

        function publish(version, status) {
            host.snapshot = {update: {version, status}, capabilities: {auto_update: true}};
            popup.sync();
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
    }
}
