cmake_minimum_required(VERSION 3.21)
project(lnome-settings C)

set(CMAKE_C_STANDARD 23)
set(CMAKE_EXPORT_COMPILE_COMMANDS ON)
if(NOT CMAKE_BUILD_TYPE)
	set(CMAKE_BUILD_TYPE RelWithDebInfo)
endif()

find_package(PkgConfig REQUIRED)
pkg_check_modules(GTK4 REQUIRED IMPORTED_TARGET gtk4)

add_executable(lnome-settings main.c settings.c)
target_compile_options(lnome-settings PRIVATE -Wall -Wextra -Wno-unused-parameter)
target_link_libraries(lnome-settings PRIVATE PkgConfig::GTK4)
install(TARGETS lnome-settings RUNTIME DESTINATION bin)
