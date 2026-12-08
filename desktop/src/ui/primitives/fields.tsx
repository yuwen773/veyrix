import type { ComponentProps, ComponentPropsWithRef } from 'react'
import { Combobox, Glass } from 'glisse'

export function Choice({ readOnly, ...props }: ComponentProps<typeof Combobox>) {
  return <Combobox {...props} readOnly={readOnly} empty="没有匹配选项"
    aria-autocomplete={readOnly ? 'none' : 'list'}
    onFocus={event => { if (!readOnly) event.target.select() }}
    onKeyDown={event => {
      if (readOnly && event.currentTarget.getAttribute('aria-expanded') !== 'true'
        && (event.key === 'Enter' || event.key === ' ')) {
        event.preventDefault()
        event.currentTarget.click()
      }
    }} />
}

export function PasswordField(props: Omit<ComponentPropsWithRef<'input'>, 'type'>) {
  // Keep one uncontrolled password value so takePassword can clear it synchronously.
  return <Glass className="lg-input password-field"><input {...props} type="password" /></Glass>
}
