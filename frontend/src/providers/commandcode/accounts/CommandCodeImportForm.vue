<script setup lang="ts">
import { ZForm, ZFormItem, ZInput, ZSwitch } from '@codex-proxy/ui'
import { onActivated, ref, useTemplateRef } from 'vue'
import { useI18n } from 'vue-i18n'

const props = defineProps<{ disabled: boolean }>()
const emit = defineEmits<{
  create: [document: { authentication_kind: 'subscription_key', api_key: string, allow_independent_requests: boolean }]
}>()
const { t } = useI18n({ useScope: 'global' })
const connection = ref({ apiKey: '', allowIndependentRequests: false })
const form = useTemplateRef<InstanceType<typeof ZForm>>('form')

onActivated(() => form.value?.clearValidate())

async function submit() {
  if (!props.disabled && await form.value?.validate().catch(() => false)) {
    emit('create', {
      authentication_kind: 'subscription_key',
      api_key: connection.value.apiKey,
      allow_independent_requests: connection.value.allowIndependentRequests,
    })
  }
}
</script>

<template>
  <ZForm ref="form" :model="{ connection }" scroll-to-error focus-on-error novalidate @submit="submit">
    <ZFormItem class="col-span-full" prop="connection.apiKey" :show-message="false" :label="t('common.fields.subscriptionKey')" required :rules="[{ required: true, message: t('accounts.credentials.enterUpstreamKey') }]">
      <ZInput v-model="connection.apiKey" type="password" :placeholder="t('accounts.credentials.enterUpstreamKey')" :disabled="disabled" autocomplete="new-password" autocapitalize="none" autocorrect="off" :spellcheck="false" />
    </ZFormItem>
    <ZFormItem class="col-span-full" :label="t('accounts.credentials.allowIndependentRequests')">
      <ZSwitch v-model="connection.allowIndependentRequests" :disabled="disabled" :aria-label="t('accounts.credentials.allowIndependentRequests')" />
    </ZFormItem>
  </ZForm>
</template>
