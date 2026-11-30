import QtQuick
import org.asteroid.controls

Item {
    id: page

    property var service
    property var pop
    property int depth

    Column {
        anchors.centerIn: parent
        width: parent.width
        spacing: Dims.l(3)

        Label {
            x: Dims.w(12)
            width: Dims.w(76)
            textFormat: Text.PlainText
            horizontalAlignment: Text.AlignHCenter
            wrapMode: Text.WrapAnywhere
            font.pixelSize: Dims.l(6)
            text: service.told.host || ""
        }

        Label {
            x: Dims.w(12)
            width: Dims.w(76)
            textFormat: Text.PlainText
            horizontalAlignment: Text.AlignHCenter
            elide: Text.ElideRight
            font.pixelSize: Dims.l(6)
            opacity: 0.7
            text: service.told.user || ""
        }

        ProblemText {
            x: Dims.w(12)
            width: Dims.w(76)
            problem: service.problem === "storage" ? "storage" : ""
        }

        ListItem {
            //% "Sign out"
            title: qsTrId("id-sign-out")
            iconName: "ios-log-out"
            labelFontSize: Dims.l(7)
            onClicked: remorse.start()
        }
    }

    PageHeader {
        //% "Settings"
        text: qsTrId("id-settings")
    }

    RemorseTimer {
        id: remorse
        duration: 3000
        gaugeSegmentAmount: 6
        gaugeStartDegree: -130
        gaugeEndFromStartDegree: 265
        //% "Signing out"
        action: qsTrId("id-signing-out")
        //% "Tap to cancel"
        cancelText: qsTrId("id-tap-to-cancel")
        onTriggered: service.call("SignOut", [])
    }
}
