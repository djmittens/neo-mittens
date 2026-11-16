# Builds delos-construct.so against the Hyprland that is installed.
# Rebuild after every Hyprland update: a plugin only loads into the version
# it was built for.
CXX ?= g++
CXXFLAGS = -shared -fPIC -O2 -g -std=c++2b -Wall -Wno-c++11-narrowing
INCLUDES = $(shell pkg-config --cflags hyprland pixman-1 libdrm pangocairo libinput libudev wayland-server xkbcommon)
TARGET = delos-construct.so

all: $(TARGET)

$(TARGET): main.cpp
	$(CXX) $(CXXFLAGS) $(INCLUDES) $< -o $@

clean:
	rm -f ./$(TARGET)

.PHONY: all clean
