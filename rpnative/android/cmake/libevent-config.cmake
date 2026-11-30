# libevent, as chiaki's lib looks for it: holepunch.c includes event2/ and is
# compiled even for a session that never uses PSN's relay, so the symbols have
# to resolve at link time. The real library is built from source by the Android
# branch of ../../CMakeLists.txt; this shim is only what find_package(libevent)
# needs to see.
set(LIBEVENT_INCLUDE_DIRS "${P5RP_LIBEVENT_INCLUDE_DIRS}")
set(LIBEVENT_LIBRARIES event_core_static event_extra_static event_pthreads_static)
set(libevent_FOUND TRUE)
set(LIBEVENT_FOUND TRUE)
