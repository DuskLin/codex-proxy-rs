<script setup lang="ts">
import type { Account, AccountConnectionUpdate } from '@/api'
import { ZFormItem, ZInput, ZSwitch } from '@codex-proxy/ui'
import { computed, ref, shallowRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { getAccountDetail } from '@/api'
import { useRequestState } from '@/composables/useRequestState'
import { notification as ZNotification } from '@/plugins/notification'
import { errorMessage } from '@/utils/operation'

const props = defineProps<{ account: Account, open: boolean, disabled: boolean }>()
const { t } = useI18n({ useScope: 'global' })
const connection = ref({ apiKey: '', allowIndependentRequests: false })
const saved = shallowRef<boolean>()
const request = useRequestState(cause => ZNotification.error({
  message: errorMessage(cause, t('accounts.editor.loadError')),
}))
const ready = computed(() => saved.value !== undefined)
const canSave = computed(() => ready.value)
const change = computed<AccountConnectionUpdate | undefined>(() => {
  if (!ready.value || saved.value === undefined)
    return undefined
  const allowChanged = connection.value.allowIndependentRequests !== saved.value
  if (!allowChanged && !connection.value.apiKey)
    return undefined
  return {
    apiKey: connection.value.apiKey || undefined,
    allowIndependentRequests: connection.value.allowIndependentRequests,
  }
})

async function load(accountId: string) {
  const requestId = request.start()
  try {
    const detail = await getAccountDetail({ accountId }, { signal: request.signal, silent: true })
    if (!request.isCurrent(requestId))
      return
    const allow = detail.credentialConfiguration?.allow_independent_requests === true
    connection.value = { apiKey: '', allowIndependentRequests: allow }
    saved.value = allow
  }
  catch (cause) {
    request.fail(requestId, cause)
  }
  finally {
    request.finish(requestId)
  }
}

watch([
  () => props.open,
  () => props.account,
], ([visible, account]) => {
  request.invalidate()
  connection.value = { apiKey: '', allowIndependentRequests: false }
  saved.value = undefined
  if (visible)
    void load(account.id)
}, { immediate: true })

defineExpose({ formModel: connection, canSave, change })
</script>

<template>
  <ZFormItem class="col-span-full" :label="t('common.fields.subscriptionKey')">
    <ZInput v-model="connection.apiKey" type="password" :placeholder="t('accounts.credentials.apiKeyPlaceholder')" :disabled="disabled || !ready" autocomplete="new-password" autocapitalize="none" autocorrect="off" :spellcheck="false" />
  </ZFormItem>
  <ZFormItem class="col-span-full" :label="t('accounts.credentials.allowIndependentRequests')">
    <ZSwitch v-model="connection.allowIndependentRequests" :disabled="disabled || !ready" :aria-label="t('accounts.credentials.allowIndependentRequests')" />
  </ZFormItem>
</template>
