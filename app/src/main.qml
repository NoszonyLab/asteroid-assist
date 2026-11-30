import QtQuick
import org.asteroid.controls

Application {
    id: app

    centerColor: "#1B6E8C"
    outerColor: "#04141C"

    Service { id: assist }

    Component { id: addressPage; AddressPage { service: assist } }
    Component { id: settingsPage; SettingsPage { service: assist } }
    Component { id: codePage; CodePage { service: assist } }
    Component {
        id: signInPage
        SignInPage { service: assist; stack: layers; addressComponent: addressPage }
    }
    Component {
        id: assistPage
        AssistPage { service: assist; stack: layers; settingsComponent: settingsPage }
    }

    // Nothing until the daemon has answered.
    Component { id: emptyPage; Item {} }

    // What is recorded must be seen to be.
    property string phase: assist.phase
    onPhaseChanged: {
        popAll.interval = Math.max(1, popAll.moved + 250 - Date.now())
        if (phase !== "idle")
            popAll.restart()
    }

    // A page that is still moving in would leave its place empty.
    Timer {
        id: popAll
        property double moved: 0
        onTriggered: {
            while (app.phase !== "idle" && layers.layers.length > 0)
                layers.pop(layers.currentLayer)
        }
    }

    Connections {
        target: layers
        function onLayersChanged() { popAll.moved = Date.now() }
    }

    LayerStack {
        id: layers
        win: app
        firstPage: {
            switch (assist.signIn) {
            case "in": return assistPage
            case "code":
            case "finishing": return codePage
            case "out":
            case "searching": return signInPage
            default: return emptyPage
            }
        }
    }
}
