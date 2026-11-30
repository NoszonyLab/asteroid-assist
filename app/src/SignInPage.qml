import QtQuick
import org.asteroid.controls

Item {
    id: page

    property var service
    property var stack
    property var addressComponent
    property bool searching: service.signIn === "searching"

    Component.onCompleted: search()

    function search() {
        service.call("Discover", [])
    }

    Flickable {
        anchors.fill: parent
        contentHeight: column.height + Dims.h(46)

        Column {
            id: column
            y: Dims.h(23)
            width: parent.width

            Label {
                x: Dims.w(12)
                width: Dims.w(76)
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.Wrap
                font.pixelSize: Dims.l(5.5)
                text: {
                    if (page.searching)
                        //% "Looking for Home Assistant"
                        return qsTrId("id-searching")
                    if (service.told.found.length > 0)
                        //% "Is one of these yours?"
                        return qsTrId("id-found")
                    //% "No Home Assistant found in this network"
                    return qsTrId("id-none-found")
                }
            }

            ProblemText {
                x: Dims.w(12)
                width: Dims.w(76)
                problem: service.problem
            }

            Repeater {
                model: service.told.found

                Item {
                    width: column.width
                    height: Math.max(Dims.h(18), address.height + Dims.h(6))

                    HighlightBar { onClicked: service.call("SignIn", [modelData]) }

                    Label {
                        id: address
                        anchors.centerIn: parent
                        width: Dims.w(80)
                        textFormat: Text.PlainText
                        horizontalAlignment: Text.AlignHCenter
                        wrapMode: Text.WrapAnywhere
                        font.pixelSize: Dims.l(6)
                        text: modelData
                    }
                }
            }

            ListItem {
                //% "Type the address"
                title: qsTrId("id-type")
                iconName: "ios-create"
                labelFontSize: Dims.l(6)
                onClicked: stack.push(addressComponent, {})
            }

            ListItem {
                //% "Search again"
                title: qsTrId("id-search")
                iconName: "ios-search"
                labelFontSize: Dims.l(6)
                opacity: page.searching ? 0.4 : 1
                enabled: !page.searching
                onClicked: page.search()
            }
        }
    }

    PageHeader {
        //% "Sign in"
        text: qsTrId("id-sign-in")
    }
}
