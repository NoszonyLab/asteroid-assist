import QtQuick
import org.asteroid.controls
import Nemo.KeepAlive

Item {
    id: page

    property var service
    property var stack
    property var settingsComponent

    property string phase: service.phase
    property bool recording: phase === "listening"
    property bool busy: phase !== "idle"

    DisplayBlanking { preventBlanking: page.busy && service.awake }

    Flickable {
        id: words
        anchors.fill: parent
        contentHeight: Math.max(height, column.height + Dims.h(64))
        boundsBehavior: Flickable.StopAtBounds

        MouseArea {
            width: words.width
            height: words.contentHeight
            onClicked: service.call(page.busy ? "Finish" : "Listen", [])
        }

        Column {
            id: column
            anchors.centerIn: parent
            width: Dims.w(76)
            spacing: Dims.l(3)

            Label {
                width: parent.width
                textFormat: Text.PlainText
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.Wrap
                font.pixelSize: Dims.l(5)
                opacity: 0.7
                visible: text !== ""
                text: service.told.heard || ""
            }

            Label {
                width: parent.width
                textFormat: Text.PlainText
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.Wrap
                font.pixelSize: Dims.l(7)
                visible: text !== ""
                text: service.told.answer || ""
            }

            ProblemText {
                width: parent.width
                problem: page.busy ? "" : service.problem
            }

            Label {
                width: parent.width
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.Wrap
                font.pixelSize: Dims.l(6)
                visible: text !== ""
                text: {
                    switch (page.phase) {
                    //% "Wait for the vibration"
                    case "starting": return qsTrId("id-starting")
                    //% "Speak now"
                    case "listening": return qsTrId("id-listening")
                    case "thinking": return ""
                    case "speaking": return ""
                    }
                    //% "Tap to speak"
                    return service.problem || service.told.answer ? "" : qsTrId("id-tap")
                }
            }
        }
    }

    // The sign of a recording: always on top, red, and nowhere else.
    Rectangle {
        id: dot
        anchors {
            horizontalCenter: parent.horizontalCenter
            top: parent.top
            topMargin: Dims.h(6)
        }
        width: Dims.l(11)
        height: width
        radius: width / 2
        color: page.recording ? "#F44336" : "#20FFFFFF"

        SequentialAnimation on opacity {
            running: page.recording || page.phase === "thinking"
            loops: Animation.Infinite
            onRunningChanged: if (!running) dot.opacity = 1
            NumberAnimation { to: 0.5; duration: 600 }
            NumberAnimation { to: 1; duration: 600 }
        }

        Icon {
            anchors.fill: parent
            anchors.margins: Dims.l(1.5)
            name: page.phase === "speaking" ? "ios-volume-up"
                : page.phase === "thinking" ? "ios-more" : "ios-mic"
        }
    }

    IconButton {
        anchors {
            horizontalCenter: parent.horizontalCenter
            bottom: parent.bottom
            bottomMargin: Dims.iconButtonMargin
        }
        iconName: page.busy ? "ios-close" : "ios-settings"
        onClicked: page.busy ? service.call("Cancel", [])
                             : stack.push(settingsComponent, {})
    }
}
