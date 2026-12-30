#pragma clang diagnostic ignored "-Wmissing-prototypes"
#pragma clang diagnostic ignored "-Wmissing-braces"

#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;


struct dm_loop_state
{
    device atomic_uint* abort;
    atomic_uint hit;
};
static inline __attribute__((always_inline)) bool dm_lg_cap(thread uint& n, device dm_loop_state& s, uint site)
{
    if (++n < 262144u) return true;
    if (n == 262144u)
    {
        atomic_fetch_min_explicit(&s.hit, site, memory_order_relaxed);
        atomic_store_explicit(s.abort, 1u, memory_order_relaxed);
    }
    return false;
}
// Metal 32023.922 on the M6 can generate a quadratic slowdown when an inline atomic
// load shares a loop with device writes, even before the first poll.
static __attribute__((noinline)) uint dm_lg_read_abort(device atomic_uint* abort)
{
    return atomic_load_explicit(abort, memory_order_relaxed);
}
static inline __attribute__((always_inline)) bool dm_lg_go(thread uint& n, device dm_loop_state& s, uint site)
{
    if (!dm_lg_cap(n, s, site)) return false;
    return (n & 1023u) != 0u || dm_lg_read_abort(s.abort) == 0u;
}
template<typename T, uint Num>
struct spvUnsafeArray
{
    T elements[Num ? Num : 1];
    
    thread T& operator [] (size_t pos) thread
    {
        return elements[pos];
    }
    constexpr const thread T& operator [] (size_t pos) const thread
    {
        return elements[pos];
    }
    
    device T& operator [] (size_t pos) device
    {
        return elements[pos];
    }
    constexpr const device T& operator [] (size_t pos) const device
    {
        return elements[pos];
    }
    
    constexpr const constant T& operator [] (size_t pos) const constant
    {
        return elements[pos];
    }
    
    threadgroup T& operator [] (size_t pos) threadgroup
    {
        return elements[pos];
    }
    constexpr const threadgroup T& operator [] (size_t pos) const threadgroup
    {
        return elements[pos];
    }
};

struct S
{
    uint r[64];
};

constant uint3 gl_WorkGroupSize [[maybe_unused]] = uint3(8u, 1u, 1u);

struct spvDescriptorSetBuffer0
{
    device S* cp_s0 [[id(0)]];
};

static inline __attribute__((always_inline))
void dmsh_tg_fence()
{
    atomic_thread_fence(mem_flags::mem_device | mem_flags::mem_threadgroup, memory_order_seq_cst, thread_scope_simdgroup);
}

kernel void main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]], uint3 gl_LocalInvocationID [[thread_position_in_threadgroup]], device dm_loop_state& dm_loop [[buffer(28)]])
{
    uint dm_lg = 0u;
    threadgroup spvUnsafeArray<uint, 64> m;
    uint _12 = gl_LocalInvocationID.x;
    uint _20 = 0u;
    uint _21 = 0u;
    do
    {
        uint _26 = 0u;
        do
        {
            m[_12] = _26;
            dmsh_tg_fence();
            _20 += (1u + (m[_12] ^ _26));
            _26++;
        } while ((_26 < 100000u) && dm_lg_go(dm_lg, dm_loop, 1u) /* dm_loop_site 1: main0 */);
        _21++;
    } while ((_21 < 4u) && dm_lg_go(dm_lg, dm_loop, 2u) /* dm_loop_site 2: main0 */);
    (*spvDescriptorSet0.cp_s0).r[_12] = _20;
    (*spvDescriptorSet0.cp_s0).r[_12 + 8u] = _21;
}

