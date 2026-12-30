// The end of a run on this Mac's GPU, waited for within a limit. A shader that never ends keeps the GPU, the screen stops answering and macOS then goes down:
// the oracles never wait without one, and a run past it ends the process, which gives the GPU back. Not part of the translator.
#pragma once
#import <Metal/Metal.h>

#include <cstdio>
#include <unistd.h>

inline void wait_bounded(id<MTLCommandBuffer> cb, double seconds = 5.0) {
  const CFAbsoluteTime end = CFAbsoluteTimeGetCurrent() + seconds;
  while (cb.status != MTLCommandBufferStatusCompleted && cb.status != MTLCommandBufferStatusError) {
    if (CFAbsoluteTimeGetCurrent() > end) {
      std::fprintf(stderr, "GPU run past %.0f s: this process ends\n", seconds);
      _exit(124);
    }
    usleep(200);
  }
}
