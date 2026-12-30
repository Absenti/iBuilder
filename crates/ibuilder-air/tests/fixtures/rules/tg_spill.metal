#pragma clang diagnostic ignored "-Wunused-variable"
#pragma clang diagnostic ignored "-Wmissing-prototypes"
#pragma clang diagnostic ignored "-Wmissing-braces"

#include <metal_stdlib>
#include <simd/simd.h>
#include <metal_atomic>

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

struct In
{
    uint data[1];
};

struct Out
{
    uint data[1];
};

constant uint3 gl_WorkGroupSize [[maybe_unused]] = uint3(64u, 1u, 1u);

struct spvDescriptorSetBuffer0
{
    device In* cp_s0 [[id(0)]];
    device Out* cp_s1 [[id(1)]];
};

kernel void main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]], uint gl_LocalInvocationIndex [[thread_index_in_threadgroup]], uint3 gl_WorkGroupID [[threadgroup_position_in_grid]], uint3 dm_ntg [[threadgroups_per_grid]], device uchar* dm_tg [[buffer(30)]], device dm_loop_state& dm_loop [[buffer(28)]])
{
    uint dm_lg = 0u;
    ulong dm_tgbase = ((ulong(gl_WorkGroupID.z) * dm_ntg.y + gl_WorkGroupID.y) * dm_ntg.x + gl_WorkGroupID.x) * 49152ul;
    device spvUnsafeArray<uint, 12288>& wg = *(device spvUnsafeArray<uint, 12288>*)(dm_tg + dm_tgbase + 0);
    uint t = gl_LocalInvocationIndex;
    uint g = (((gl_WorkGroupID.z * 3u) + gl_WorkGroupID.y) * 4u) + gl_WorkGroupID.x;
    for (uint i = 0u;(i < 192u) && dm_lg_go(dm_lg, dm_loop, 1u) /* dm_loop_site 1: main0 */; i++)
    {
        wg[(i * 64u) + t] = (((g << 24u) ^ (i << 8u)) ^ t) ^ (*spvDescriptorSet0.cp_s0).data[((i * 64u) + t) & 4095u];
    }
    threadgroup_barrier(mem_flags::mem_device | mem_flags::mem_threadgroup);
    uint _86 = atomic_fetch_add_explicit((device atomic_uint*)&wg[7], t + 1u, memory_order_relaxed);
    uint n = _86;
    uint _94 = atomic_fetch_max_explicit((device atomic_uint*)&wg[12287], (g << 27u) | t, memory_order_relaxed);
    threadgroup_barrier(mem_flags::mem_device | mem_flags::mem_threadgroup);
    uint h = 2166136261u;
    for (uint i_1 = 0u;(i_1 < 192u) && dm_lg_go(dm_lg, dm_loop, 2u) /* dm_loop_site 2: main0 */; i_1++)
    {
        h = (h ^ wg[(i_1 * 64u) + (t ^ 1u)]) * 16777619u;
    }
    (*spvDescriptorSet0.cp_s1).data[(g * 64u) + t] = h ^ uint(n == 4294967295u);
}

