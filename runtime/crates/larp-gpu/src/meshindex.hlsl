// The two passes of a batch of indirect mesh draws (crate::meshemu): the
// title's mesh records become draw records, and for the draws whose program
// has a recipe the second pass writes an index buffer, so that a vertex runs
// once for the triangles around it instead of once a corner.
//
// Compiled for cs_5_1 with, from meshemu.rs: JOBS, JOB_WORDS, RECORD, ENDS,
// ARGUMENTS, READY, READY_WORDS, CORNERS, FIRST, MOST, MEMORY and LAST.

StructuredBuffer<uint> src0 : register(t0);
StructuredBuffer<uint> src1 : register(t1);
StructuredBuffer<uint> src2 : register(t2);
StructuredBuffer<uint> src3 : register(t3);
// The jobs as the CPU wrote them: their number, three words of nothing, then
// JOB_WORDS each. While the list is recorded they are still added to.
StructuredBuffer<uint> jobs : register(t4);
// The list's own memory: RECORD words of draw record a job, from ENDS on
// where the groups of each job end, from ARGUMENTS on the second pass's
// arguments, from READY on what it reads of each job.
RWStructuredBuffer<uint> plan : register(u0);
StructuredBuffer<uint> planned : register(t5);
// The index buffer, one for every batch in turn. Its first CORNERS are
// 0, 1, 2, ...: with them an indexed draw is a corner draw.
RWByteAddressBuffer indices : register(u1);
// The view heap, whole.
ByteAddressBuffer raw[] : register(t0, space1);
Buffer<float4> typed[] : register(t0, space2);

static const uint CLAMP = 1;
static const uint PACKED = 3;
static const uint NONE = 0xFFFFFFFF;

uint load(uint source, uint at) {
    uint x = 0;
    if (source == 0) x = src0[at];
    else if (source == 1) x = src1[at];
    else if (source == 2) x = src2[at];
    else x = src3[at];
    return x;
}

uint word(uint2 buffer, uint at) {
    return raw[NonUniformResourceIndex(buffer.x)].Load(buffer.y + at);
}

// A buffer's slot in the heap and its shift. Kind 1: these are they. Kind 2:
// they are in the draw's table lists, which the view at slot a shows, b bytes
// in (larp-shader, the dword of a table's list).
uint2 find(uint kind, uint a, uint b) {
    uint2 found = uint2(a, b);
    if (kind == 2) {
        uint d = raw[NonUniformResourceIndex(a)].Load(b);
        found = d >> 31 ? uint2(MEMORY, d << 4) : uint2(min(d & 0x0FFFFFFF, LAST), (d >> 26) & 12);
    }
    return found;
}

groupshared uint ends[JOBS];
groupshared uint most;

// One group for the whole table: the groups of each record, where the indices
// of each job go, and the draw records. A record over the most a dispatch
// runs is a slot the title has not filled (it leaves all ones there): it
// draws nothing, as the argument clamp makes it (crate::indirect). Mesh
// dispatches of the console's are one-dimensional.
[numthreads(JOBS, 1, 1)]
void lay(uint i : SV_GroupIndex) {
    uint groups = 0;
    uint what = 0;
    uint says = 0;
    uint4 finds = 0;
    uint2 finds_names = 0;
    uint vertices = 0;
    if (i < jobs[0]) {
        // All words of the job here, and none of the places without one: the
        // table is in system memory, and the whole pass waits for each read
        // that comes after another.
        uint at = 4 + i * JOB_WORDS;
        uint source = jobs[at];
        uint first = jobs[at + 1];
        what = jobs[at + 2];
        says = jobs[at + 3];
        finds = uint4(jobs[at + 4], jobs[at + 5], jobs[at + 6], jobs[at + 7]);
        finds_names = uint2(jobs[at + 8], jobs[at + 9]);
        vertices = jobs[at + 10];
        if (source > 3) {
            groups = first;
        } else {
            uint x = load(source, first);
            uint y = load(source, first + 1);
            uint z = load(source, first + 2);
            groups = (x > 65535 ? 0 : x) * min(y, 1) * min(z, 1);
        }
    }
    uint order = what & 3;
    ends[i] = order == 0 ? 0 : groups;
    if (i == 0) most = 0;
    GroupMemoryBarrierWithGroupSync();
    [unroll] for (uint s = 1; s < JOBS; s <<= 1) {
        if (i & s) ends[i] += ends[(i & ~(s - 1)) - 1];
        GroupMemoryBarrierWithGroupSync();
    }
    uint end = ends[i];
    uint start = order == 0 ? end : end - groups;
    // What does not fit is drawn corner by corner: from the first job that
    // does not on, none does.
    bool fits = end <= MOST;
    if (fits) InterlockedMax(most, end);
    plan[ENDS + i] = fits ? end : NONE;
    uint record[5] = { 0, 0, 0, 0, 0 };
    if (groups != 0) {
        bool indexed = order != 0 && fits;
        record[0] = indexed ? groups * CORNERS : vertices;
        record[1] = indexed ? 1 : groups;
        record[2] = indexed ? FIRST + start * CORNERS : 0;
    }
    for (uint r = 0; r < 5; r++) plan[i * RECORD + r] = record[r];
    if (order != 0 && groups != 0 && fits) {
        uint2 geometry = find((what >> 2) & 3, finds.x, finds.y);
        uint clusters = word(geometry, 0) & 0x1FFFF;
        uint shift = order == PACKED ? says >> 29 : 0;
        uint each = 0x101;
        if (shift != 0) {
            uint head = word(geometry, 12);
            each = ((head & 127) + 1) | (((head >> 7) & 127) + 1) << 8;
        }
        uint instances = 0;
        uint held = 0;
        uint list = NONE;
        uint element = 0;
        uint kind = (what >> 4) & 3;
        bool counted = (says & 0x08000000) != 0;
        bool listed = (says & 0x10000000) != 0;
        uint note = 0;
        if (order == PACKED && counted && (((what >> 6) & 3) != 0 ? listed : shift != 0)) {
            uint2 records = find(kind, finds.z, finds.w);
            note = raw[NonUniformResourceIndex(records.x)].Load(min(((says << 2) & 0x1FFFFFFC) + records.y, 0x7FFFFF80));
            if (shift != 0) instances = note >> 15;
        }
        if (order != PACKED || ((what >> 6) & 3) != 0) {
            if (listed && !(order == PACKED && counted)) {
                list = says & 1023;
                element = (says >> 6) & 0x1FFFF0;
            } else if (listed) {
                held = shift != 0 ? 1 : 0;
                if ((note & 0x7FFF) != 0x7FFF) {
                    uint2 names = find((what >> 6) & 3, finds_names.x, finds_names.y);
                    list = min(word(names, 2040) & 0x7FFFFFF, MEMORY - 1);
                    element = (note & 0x7FFF) << 4;
                }
            }
        }
        uint to = READY + i * READY_WORDS;
        plan[to] = order | held << 2 | shift << 4 | each << 8;
        plan[to + 1] = geometry.x;
        plan[to + 2] = geometry.y;
        plan[to + 3] = clusters;
        plan[to + 4] = instances;
        plan[to + 5] = list;
        plan[to + 6] = element;
        plan[to + 7] = start;
    }
    GroupMemoryBarrierWithGroupSync();
    if (i == 0) {
        plan[ARGUMENTS] = most;
        plan[ARGUMENTS + 1] = 1;
        plan[ARGUMENTS + 2] = 1;
    }
    indices.Store(i * 4, i);
    if (JOBS + i < CORNERS) indices.Store((JOBS + i) * 4, JOBS + i);
}

groupshared uint sixteen;
groupshared uint mine;
groupshared uint job[READY_WORDS];

// A group for each mesh group of the batch, a thread for each of its triangle
// slots: the vertices of the slot's triangle, as the program itself finds
// them (the converter's recipe.rs, which has this in its words). A slot
// without one is three times the same vertex.
[numthreads(CORNERS / 3, 1, 1)]
void fill(uint3 id : SV_GroupID, uint slot : SV_GroupIndex) {
    // The job the group belongs to is the first whose groups end past it. The
    // ends never fall (what does not fit has NONE), so: the first of the
    // sixteen jobs it is among, then the job, a thread for each end, then its
    // words, a thread for each. Halving the table takes eight reads one after
    // another, and all 128 threads wait for them.
    uint end = NONE;
    if (slot < JOBS / 16) end = planned[ENDS + slot * 16 + 15];
    if (slot == 0) {
        sixteen = 0;
        mine = 0;
    }
    GroupMemoryBarrierWithGroupSync();
    if (end <= id.x) InterlockedMax(sixteen, slot * 16 + 16);
    GroupMemoryBarrierWithGroupSync();
    if (slot < 16) {
        uint j = sixteen + slot;
        if (planned[ENDS + j] <= id.x) InterlockedMax(mine, j + 1);
    }
    GroupMemoryBarrierWithGroupSync();
    if (slot < READY_WORDS) job[slot] = planned[READY + max(sixteen, mine) * READY_WORDS + slot];
    GroupMemoryBarrierWithGroupSync();
    uint order = job[0] & 3;
    uint shift = (job[0] >> 4) & 7;
    uint2 geometry = uint2(job[1], job[2]);
    uint clusters = job[3];
    uint group = id.x - job[7];
    uint first = group << shift;
    uint at = first;
    uint copy = 0;
    if (shift != 0) {
        at += slot / ((job[0] >> 8) & 255);
        copy = slot / ((job[0] >> 16) & 255);
    }
    uint cluster = NONE;
    if (job[5] != NONE) {
        uint element = job[6] + (job[0] & 4 ? min(job[4] - 1, at) : at);
        cluster = asuint(typed[NonUniformResourceIndex(job[5])].Load(min(element, 0x7FFFFFF)).x);
        if (order != PACKED) cluster &= 0xFFFF;
    }
    if (cluster >> 31 == 0) cluster &= 0xFFFF;
    else if (order == CLAMP) cluster = at < clusters ? at : 0;
    else cluster = at % max(clusters, 1);
    uint2 head = raw[NonUniformResourceIndex(geometry.x)].Load2(geometry.y + 12 + cluster * 16);
    uint vertices = (head.x & 127) + 1;
    uint triangles = ((head.x >> 7) & 127) + 1;
    uint copies = shift != 0 ? min(first + (1u << shift), job[4]) - first : 1;
    uint all_vertices = copies * vertices;
    uint all_triangles = copies * triangles;
    uint from = (head.y >> 16) | ((head.x << 1) & 0x10000);
    uint t = word(geometry, 12 + clusters * 16 + (slot - triangles * copy + from) * 4);
    uint3 v = (uint3(t, t >> 7, t >> 14) & 127) + vertices * copy;
    bool drawn = clusters != 0 && slot < all_triangles && all_vertices - 1 < 128 && all_triangles - 1 < 128
        && all(v < all_vertices) && v.x != v.y && v.y != v.z && v.x != v.z;
    uint base = 0x80000000 | group << 7;
    indices.Store3((FIRST + id.x * CORNERS + slot * 3) * 4, base | (drawn ? v : 0));
}
