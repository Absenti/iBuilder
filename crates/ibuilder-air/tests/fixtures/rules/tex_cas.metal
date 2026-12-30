#pragma clang diagnostic ignored "-Wunused-variable"
#pragma clang diagnostic ignored "-Wmissing-prototypes"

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
template <typename ImageT>
void spvImageFence(ImageT img) { img.fence(); }

struct Out
{
    int data[1];
};

constant uint3 gl_WorkGroupSize [[maybe_unused]] = uint3(8u, 8u, 1u);

struct spvDescriptorSetBuffer0
{
    texture2d<uint, access::read_write> cp_i0_r32ui [[id(0)]];
    texture3d<int, access::read_write> cp_i1_r32i [[id(1)]];
    device Out* cp_s0 [[id(2)]];
};

kernel void main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]], uint3 gl_GlobalInvocationID [[thread_position_in_grid]], device dm_loop_state& dm_loop [[buffer(28)]])
{
    uint dm_lg = 0u;
    int2 p = int2(gl_GlobalInvocationID.xy);
    uint t = (gl_GlobalInvocationID.y * 16u) + gl_GlobalInvocationID.x;
    spvImageFence(spvDescriptorSet0.cp_i0_r32ui);
    uint held = spvDescriptorSet0.cp_i0_r32ui.read(uint2(p)).x;
    uint _44 = held + (t & 1u);
    uint _50;
    uint4 _155;
    do
    {
        _155.x = _44;
    } while ((!spvDescriptorSet0.cp_i0_r32ui.atomic_compare_exchange_weak(uint2(p), &_155, 5000u + t) && _155.x == _44) && dm_lg_go(dm_lg, dm_loop, 1u) /* dm_loop_site 1: main0 */);
    _50 = _155.x;
    uint a = _50;
    spvImageFence(spvDescriptorSet0.cp_i1_r32i);
    int deep = spvDescriptorSet0.cp_i1_r32i.read(uint3(int3(p, 3))).x;
    int _78 = (deep + int(t % 3u)) - 1;
    int _85;
    int4 _157;
    do
    {
        _157.x = _78;
    } while ((!spvDescriptorSet0.cp_i1_r32i.atomic_compare_exchange_weak(uint3(int3(p, 3)), &_157, (-7) - int(t)) && _157.x == _78) && dm_lg_go(dm_lg, dm_loop, 2u) /* dm_loop_site 2: main0 */);
    _85 = _157.x;
    int b = _85;
    int _93 = (-7) - int(t);
    int _97;
    int4 _159;
    do
    {
        _159.x = _93;
    } while ((!spvDescriptorSet0.cp_i1_r32i.atomic_compare_exchange_weak(uint3(int3(p, 3)), &_159, int(t)) && _159.x == _93) && dm_lg_go(dm_lg, dm_loop, 3u) /* dm_loop_site 3: main0 */);
    _97 = _159.x;
    int c = _97;
    (*spvDescriptorSet0.cp_s0).data[4u * t] = int(a);
    (*spvDescriptorSet0.cp_s0).data[(4u * t) + 1u] = b;
    (*spvDescriptorSet0.cp_s0).data[(4u * t) + 2u] = c;
    int seen = 0;
    for (int i = 0;(i < 512) && dm_lg_go(dm_lg, dm_loop, 4u) /* dm_loop_site 4: main0 */; i++)
    {
        int _140;
        int4 _161;
        do
        {
            _161.x = seen;
        } while ((!spvDescriptorSet0.cp_i1_r32i.atomic_compare_exchange_weak(uint3(int3(1, 2, 5)), &_161, seen + 1) && _161.x == seen) && dm_lg_go(dm_lg, dm_loop, 5u) /* dm_loop_site 5: main0 */);
        _140 = _161.x;
        int was = _140;
        if (was == seen)
        {
            break;
        }
        seen = was;
    }
}

