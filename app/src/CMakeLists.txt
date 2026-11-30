add_library(asteroid-assist main.cpp)
set_target_properties(asteroid-assist PROPERTIES PREFIX "")

asteroid_app_qml_module(asteroid-assist
	main.qml
	Service.qml
	AddressPage.qml
	AssistPage.qml
	CodePage.qml
	ProblemText.qml
	SettingsPage.qml
	SignInPage.qml
	QrCode.qml
)

target_link_libraries(
	asteroid-assist
	PUBLIC
		Asteroid::AsteroidApp6
)

install(
	TARGETS asteroid-assist
	DESTINATION ${CMAKE_INSTALL_LIBDIR}
)
