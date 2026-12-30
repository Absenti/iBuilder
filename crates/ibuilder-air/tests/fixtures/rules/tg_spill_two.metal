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

struct Out
{
    float4 data[1];
};

constant uint3 gl_WorkGroupSize [[maybe_unused]] = uint3(8u, 4u, 2u);

struct spvDescriptorSetBuffer0
{
    device Out* cp_s0 [[id(0)]];
};

kernel void main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]], uint gl_LocalInvocationIndex [[thread_index_in_threadgroup]], uint3 gl_GlobalInvocationID [[thread_position_in_grid]], uint3 dm_tgid [[threadgroup_position_in_grid]], uint3 dm_ntg [[threadgroups_per_grid]], device uchar* dm_tg [[buffer(30)]], device dm_loop_state& dm_loop [[buffer(28)]])
{
    uint dm_lg = 0u;
    ulong dm_tgbase = ((ulong(dm_tgid.z) * dm_ntg.y + dm_tgid.y) * dm_ntg.x + dm_tgid.x) * 34816ul;
    device spvUnsafeArray<float4, 2048>& a = *(device spvUnsafeArray<float4, 2048>*)(dm_tg + dm_tgbase + 0);
    device spvUnsafeArray<uint, 512>& b = *(device spvUnsafeArray<uint, 512>*)(dm_tg + dm_tgbase + 32768);
    uint t = gl_LocalInvocationIndex;
    uint at = ((gl_GlobalInvocationID.z * 4096u) + (gl_GlobalInvocationID.y * 256u)) + gl_GlobalInvocationID.x;
    for (uint i = 0u;(i < 32u) && dm_lg_go(dm_lg, dm_loop, 1u) /* dm_loop_site 1: main0 */; i++)
    {
        a[(i * 64u) + t] = float4(float(at), float(i), float(t), 1.0);
    }
    for (uint i_1 = 0u;(i_1 < 8u) && dm_lg_go(dm_lg, dm_loop, 2u) /* dm_loop_site 2: main0 */; i_1++)
    {
        b[(i_1 * 64u) + t] = (at * 8u) + i_1;
    }
    threadgroup_barrier(mem_flags::mem_device | mem_flags::mem_threadgroup);
    float4 s = float4(0.0);
    for (uint i_2 = 0u;(i_2 < 32u) && dm_lg_go(dm_lg, dm_loop, 3u) /* dm_loop_site 3: main0 */; i_2++)
    {
        s += a[(i_2 * 64u) + (63u - t)];
    }
    uint x = 0u;
    for (uint i_3 = 0u;(i_3 < 8u) && dm_lg_go(dm_lg, dm_loop, 4u) /* dm_loop_site 4: main0 */; i_3++)
    {
        x ^= (b[(i_3 * 64u) + (63u - t)] * (i_3 + 1u));
    }
    (*spvDescriptorSet0.cp_s0).data[at] = s + float4(float(x & 65535u));
}

