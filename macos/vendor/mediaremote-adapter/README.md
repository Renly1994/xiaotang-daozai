# MediaRemoteAdapter

Source subset of [ungive/mediaremote-adapter](https://github.com/ungive/mediaremote-adapter/tree/9e9dcbe4f05e322a35e818c256b3e960c3a74f28), BSD-3-Clause. See LICENSE.

The macOS package builds the framework from source with scripts/build-media.sh. Only the get, send and seek entry points are used by Daozai. The upstream test client and CMake project are not bundled.

Daozai also reads the separate artwork callback in src/adapter/get.m when macOS omits the image from the metadata dictionary.
