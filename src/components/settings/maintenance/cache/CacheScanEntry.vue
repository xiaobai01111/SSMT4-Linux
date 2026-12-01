<script lang="ts">
import type { CacheState } from '@/features/storage/cache'

const states: Record<CacheState, { label: string, tone: string }> = {
  Safe: { label: 'cache.state.safe', tone: 'badge-success' }, Retained: { label: 'cache.state.retained', tone: 'badge-info' },
  InUse: { label: 'cache.state.inUse', tone: 'badge-info' }, RecoveryRequired: { label: 'cache.state.recoveryRequired', tone: 'badge-warning' },
  Unknown: { label: 'cache.state.unknown', tone: '' },
}
</script>

<script setup lang="ts">
import { formatCacheBytes, translateCacheReason, type CacheItem } from '@/features/storage/cache'
import { useCacheManagementStore } from '@/stores/storage/cacheManagement'

const { item } = defineProps<{ item: CacheItem }>()
const t = useUiText()
const store = useCacheManagementStore()
// 展示行只有总量。需要逐个选择时才读取本次快照的一页成员。
const members = computed(() => store.memberPage?.id === item.id ? store.memberPage : undefined)
const size = computed(() => formatCacheBytes(item.allocated))
const name = computed(() => item.gameDownloadBlock
  ? t('cache.scan.gameDownloadBlocks', { n: item.count, game: item.label })
  : item.name)

function toggleMember(id: string, event: Event) {
  store.toggle(id, (event.target as HTMLInputElement).checked)
}
</script>

<template>
  <tr>
    <td>
      <button v-if="item.count > 1 && item.selectable" type="button" class="btn btn-xs" :aria-expanded="!!members"
        :disabled="store.busy" @click="members ? store.memberPage = undefined : store.readPage(0, item.id)">
        {{ t(members ? 'cache.scan.collapseMembers' : 'cache.scan.expandMembers') }}
      </button>
      <input v-else-if="item.selectable" type="checkbox" class="checkbox checkbox-sm" :checked="store.selected.has(item.id)"
        :disabled="store.busy" :aria-label="t('cache.scan.selectName', { name })" @change="toggleMember(item.id, $event)">
    </td>
    <th scope="row"><bdi>{{ name }}</bdi><template v-if="!item.gameDownloadBlock && item.count > 1"> × {{ item.count }}</template>
      <span class="reason">{{ translateCacheReason(item, t) ?? item.reason }}</span>
    </th>
    <td>
      <span class="badge badge-sm badge-soft" :class="states[item.state].tone">{{ t(states[item.state].label) }}</span>
      <small v-if="item.orphaned" class="reason">{{ t('cache.scan.orphaned') }}</small>
    </td>
    <td class="allocation" :title="`${item.allocated} B`">
      {{ item.count > 1 ? t('cache.scan.groupAllocated', { size }) : size }}
      <small v-if="item.shared" class="reason">{{ t('cache.sharedBlocks') }}</small>
    </td>
  </tr>
  <template v-if="members">
    <!-- 成员游标只用于翻页；选择始终使用宿主返回的编号，不从行号推算。 -->
    <tr v-if="members.offset || members.next !== null">
      <td colspan="4"><div class="member-pages">
        <span role="status">{{ t('cache.scan.memberRange', { first: members.offset + 1, last: members.offset + members.items.length, total: item.count }) }}</span>
        <button type="button" class="btn btn-xs" :disabled="!members.offset || store.busy"
          @click="store.readPage(Math.max(0, members.offset - 50), item.id)">{{ t('cache.previousPage') }}</button>
        <button type="button" class="btn btn-xs" :disabled="members.next === null || store.busy"
          @click="store.readPage(members.next, item.id)">{{ t('cache.nextPage') }}</button>
      </div></td>
    </tr>
    <tr v-for="member in members.items" :key="member.id">
      <td><input :id="`cache-member-${member.id}`" type="checkbox" class="checkbox checkbox-sm" :disabled="store.busy"
        :checked="store.selected.has(member.id)" @change="toggleMember(member.id, $event)"></td>
      <th colspan="2" scope="row"><label :for="`cache-member-${member.id}`">{{ t('cache.scan.memberLabel', { id: member.id }) }}</label></th>
      <td class="allocation" :title="`${member.allocated} B`">{{ formatCacheBytes(member.allocated) }}</td>
    </tr>
  </template>
</template>

<style scoped>
.reason { display: block; color: var(--appearance-muted); font-size: 0.8125rem; font-weight: 400; overflow-wrap: anywhere; }
.allocation { white-space: nowrap; font-variant-numeric: tabular-nums; }
.member-pages { display: flex; align-items: center; gap: 0.5rem; }
</style>
