cmake_minimum_required(VERSION 3.21)
project(lnome-askpass C)

set(CMAKE_C_STANDARD 23)
set(CMAKE_EXPORT_COMPILE_COMMANDS ON)
if(NOT CMAKE_BUILD_TYPE)
	set(CMAKE_BUILD_TYPE RelWithDebInfo)
endif()

find_package(PkgConfig REQUIRED)
pkg_check_modules(GTK4 REQUIRED IMPORTED_TARGET gtk4)

add_executable(lnome-askpass lnome-askpass.c)
target_compile_options(lnome-askpass PRIVATE -Wall -Wextra -Wno-unused-parameter)
target_link_libraries(lnome-askpass PRIVATE PkgConfig::GTK4)
install(TARGETS lnome-askpass RUNTIME DESTINATION bin)
