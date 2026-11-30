import QtQuick
import Nemo.DBus 2.0

// The daemon, as the pages see it.
Item {
    id: service

    property var told: ({ phase: "idle", sign_in: "unknown", problem: "", found: [] })
    property string phase: told.phase
    property string signIn: told.sign_in
    property string problem: told.problem
    property bool awake: Qt.application.active

    onAwakeChanged: if (awake) hello()

    // The daemon records only while the app is there.
    function hello() {
        call("Hello", [])
        bus.typedCall("GetState", [], apply, function (error, message) {
            console.warn("assist:", message || error)
        })
    }

    // An answer can be older than what has been told since.
    function apply(json) {
        var now = JSON.parse(json)
        if (now.epoch === told.epoch && now.count < told.count)
            return
        if (now.call !== told.call && told.epoch !== undefined)
            call("Hello", [])
        told = now
    }

    function call(method, args) {
        bus.typedCall(method, args.map(function (value) {
            return { "type": "s", "value": value }
        }), function () {}, function (error, message) {
            console.warn("assist:", method, message || error)
        })
    }

    DBusInterface {
        id: bus
        bus: DBus.SessionBus
        service: "org.asteroidos.Assist"
        path: "/org/asteroidos/Assist"
        iface: "org.asteroidos.Assist1"
        signalsEnabled: true

        // Typed, or the plugin does not find it.
        function stateChanged(state: string) {
            service.apply(state)
        }
    }

    // A daemon that was started again does not know of the app.
    Timer {
        interval: 10000
        repeat: true
        running: service.awake
        onTriggered: service.hello()
    }

    Component.onCompleted: hello()
}
