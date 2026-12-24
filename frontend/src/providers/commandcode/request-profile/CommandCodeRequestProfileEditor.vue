<script setup lang="ts">
defineProps<{
  active?: boolean
  disabled?: boolean
  allowInherit?: boolean
  allowPreserve?: boolean
  draft?: unknown
  saveDraft?: (value: unknown) => void
}>()

const profile = defineModel<unknown>()
defineExpose({ profile })
</script>

<template>
  <div>
    <slot name="source-extra" />
  </div>
</template>
