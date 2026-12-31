import { Select, SelectItem } from '@carbon/react';
import { useSliceT } from '../../i18n';
import { PREVIEW_MESSAGES } from '../../i18n/previewMessages';
import type { Session } from './PreviewSessions';

export function Replacement({ items, selected, choose }: {
  items: readonly Session[]; selected?: Session; choose: (item?: Session) => void;
}) {
  const t = useSliceT(PREVIEW_MESSAGES);
  return <>
    <Select id="preview-replace" labelText={t('limit')} value={items.indexOf(selected!)}
      onChange={(e) => choose(items[Number(e.target.value)])}>
      <SelectItem value={-1} text={t('chooseStop')} disabled />
      {items.map((item, index) => <SelectItem key={item.id} value={index} text={item.label + ' / ' + item.name} />)}
    </Select>
    <p>{t('disconnect')}</p>
  </>;
}
