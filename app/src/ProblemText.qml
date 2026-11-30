import QtQuick
import org.asteroid.controls

Label {
    property string problem

    textFormat: Text.PlainText
    horizontalAlignment: Text.AlignHCenter
    wrapMode: Text.Wrap
    font.pixelSize: Dims.l(6)
    color: "#FF8A80"
    visible: problem !== ""
    text: {
        switch (problem) {
        case "": return ""
        //% "No connection to Home Assistant"
        case "offline": return qsTrId("id-offline")
        //% "The certificate is not valid, or the time of the watch is wrong"
        case "certificate": return qsTrId("id-certificate")
        //% "Signed out by Home Assistant"
        case "signed_out": return qsTrId("id-signed-out")
        //% "Home Assistant refuses this user"
        case "denied": return qsTrId("id-denied")
        //% "Nothing heard"
        case "no_speech": return qsTrId("id-no-speech")
        //% "Home Assistant takes too long"
        case "timeout": return qsTrId("id-timeout")
        //% "The microphone does not work"
        case "microphone": return qsTrId("id-microphone")
        //% "Not recorded: the app was too late"
        case "no_window": return qsTrId("id-no-window")
        //% "Connect the watch to Wi-Fi to sign in"
        case "no_wifi": return qsTrId("id-no-wifi")
        //% "The watch cannot keep the sign-in"
        case "storage": return qsTrId("id-storage")
        //% "It did not work"
        default: return qsTrId("id-failed")
        }
    }
}
