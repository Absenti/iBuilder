// Translation time budget (iBuilderNX addition, not upstream spirv2air).
//
// A shader whose translation runs past its budget is given up, not killed: the lowering and the passes call
// budget_tick() in their loops, and a tick past the deadline throws BudgetExceeded, which the FFI entry points report as
// status 2 (unsupported), so the build keeps the shader's `.metal`. Everything the translation made lives in the module's
// arena, so unwinding out of a pass leaks nothing.
//
// The deadline is per thread (the build translates shaders on several threads at once): BudgetScope sets it at an FFI
// entry and clears it on the way out; a translation that calls another one inside keeps the outer deadline.
#pragma once

#include <chrono>
#include <cstdint>
#include <stdexcept>

namespace spirv2air {

struct BudgetExceeded : std::runtime_error {
  BudgetExceeded() : std::runtime_error("translation budget exceeded") {}
};

// Per-shader budget in microseconds when none was set for the thread: 30 s, far above any real shader's translation
// time, so only a translation that would otherwise hang the build stops.
constexpr int64_t kDefaultBudgetUs = 30'000'000;

namespace budget_detail {
using Clock = std::chrono::steady_clock;
// -1 = default budget, 0 = no budget, > 0 = this many microseconds
inline thread_local int64_t budget_us = -1;
inline thread_local bool armed = false;
inline thread_local Clock::time_point deadline{};
inline thread_local uint32_t ticks = 0;
}  // namespace budget_detail

// The budget of the translations this thread starts from now on (see budget_detail::budget_us).
inline void setThreadBudgetUs(int64_t us) { budget_detail::budget_us = us; }

// Throws BudgetExceeded once the deadline has passed. Reads the clock every 64th call only, so a loop can tick once per
// iteration; budget_check() reads it every time (for a pass boundary).
inline void budget_check() {
  using namespace budget_detail;
  if (armed && Clock::now() >= deadline) throw BudgetExceeded();
}
inline void budget_tick() {
  using namespace budget_detail;
  if (armed && (++ticks & 63) == 0 && Clock::now() >= deadline) throw BudgetExceeded();
}

// Arms the thread's deadline for one translation, unless an outer translation already did.
class BudgetScope {
 public:
  BudgetScope() {
    using namespace budget_detail;
    if (armed) return;
    int64_t us = budget_us < 0 ? kDefaultBudgetUs : budget_us;
    if (us == 0) return;
    owner_ = true;
    armed = true;
    ticks = 0;
    deadline = Clock::now() + std::chrono::microseconds(us);
  }
  ~BudgetScope() {
    if (owner_) budget_detail::armed = false;
  }
  BudgetScope(const BudgetScope &) = delete;
  BudgetScope &operator=(const BudgetScope &) = delete;

 private:
  bool owner_ = false;
};

}  // namespace spirv2air
