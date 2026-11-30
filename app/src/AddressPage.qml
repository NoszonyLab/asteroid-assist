import QtQuick
import org.asteroid.controls

Item {
    id: page

    property var service
    property var pop
    property int depth

    TextField {
        id: field
        anchors.centerIn: parent
        width: Dims.w(84)
        //% "home.example.org"
        previewText: qsTrId("id-address")
        inputMethodHints: Qt.ImhUrlCharactersOnly | Qt.ImhNoAutoUppercase | Qt.ImhNoPredictiveText
        Component.onCompleted: forceActiveFocus()
    }

    ProblemText {
        anchors {
            horizontalCenter: parent.horizontalCenter
            bottom: field.top
            bottomMargin: Dims.l(2)
        }
        width: Dims.w(70)
        font.pixelSize: Dims.l(5)
        maximumLineCount: 2
        problem: service.problem
    }

    IconButton {
        anchors {
            horizontalCenter: parent.horizontalCenter
            bottom: parent.bottom
            bottomMargin: Dims.iconButtonMargin
        }
        iconName: "ios-arrow-forward"
        enabled: field.text.trim() !== ""
        opacity: enabled ? 1 : 0.4
        onClicked: service.call("SignIn", [field.text.trim()])
    }

    HandWritingKeyboard { anchors.fill: parent }

    PageHeader {
        text: qsTrId("id-type")
    }
}
