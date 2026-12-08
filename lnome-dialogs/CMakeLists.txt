cmake_minimum_required(VERSION 3.21)
project(lnome-dialogs C)

set(CMAKE_C_STANDARD 23)
set(CMAKE_EXPORT_COMPILE_COMMANDS ON)
if(NOT CMAKE_BUILD_TYPE)
	set(CMAKE_BUILD_TYPE RelWithDebInfo)
endif()

find_package(PkgConfig REQUIRED)
pkg_check_modules(GTK4 REQUIRED IMPORTED_TARGET gtk4 gio-unix-2.0)

add_executable(lnome-dialogs main.c ui.c polkit.c session.c)
target_compile_options(lnome-dialogs PRIVATE -Wall -Wextra -Wno-unused-parameter)
target_link_libraries(lnome-dialogs PRIVATE PkgConfig::GTK4)
install(TARGETS lnome-dialogs RUNTIME DESTINATION bin)
