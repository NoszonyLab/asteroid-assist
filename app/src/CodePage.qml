import QtQuick
import org.asteroid.controls
import Nemo.KeepAlive

Item {
    id: page

    property var service
    property bool explained: false
    property bool finishing: service.signIn === "finishing"

    // The watch has to stay reachable for the phone.
    DisplayBlanking { preventBlanking: service.awake }

    Rectangle {
        anchors.fill: parent
        visible: page.explained && !page.finishing
        color: "white"

        QrCode {
            anchors.centerIn: parent
            bits: service.told.qr || ""
            size: service.told.qr_size || 0
        }
    }

    StatusPage {
        visible: !page.explained || page.finishing
        icon: page.finishing ? "ios-sync" : "ios-qr-scanner"
        text: page.finishing
            //% "Signing in"
            ? qsTrId("id-finishing")
            //% "<h3>Sign in</h3>The phone has to be in the same Wi-Fi as the watch. Tap here for the code, scan it, and check the address on the phone."
            : qsTrId("id-explain")
    }

    MouseArea {
        anchors.fill: parent
        onClicked: page.explained = !page.explained
    }

    IconButton {
        anchors {
            horizontalCenter: parent.horizontalCenter
            bottom: parent.bottom
            bottomMargin: Dims.iconButtonMargin
        }
        visible: !page.explained
        iconName: "ios-close"
        onClicked: service.call("CancelSignIn", [])
    }
}
