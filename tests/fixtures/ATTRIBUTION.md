# Fixture attribution

## Ported fixtures

The files below are item texts copied verbatim from the test fixtures of
**Exiled Exchange 2** (https://github.com/Kvan7/Exiled-Exchange-2), file
`renderer/specs/Parser/items.ts`, at commit
`dc2a099b925dd3812540d1cf4188a3da0a8f68ea`. Each file holds the template string of the
`TestItem` export named in the table, with nothing added or removed.

| File | Export in `items.ts` |
| --- | --- |
| normal_item.txt | NormalItem |
| magic_item.txt | MagicItem |
| rare_item.txt | RareItem |
| unique_item.txt | UniqueItem |
| rare_with_implicit.txt | RareWithImplicit |
| uncut_skill_gem.txt | UncutSkillGem |
| uncut_spirit_gem.txt | UncutSpiritGem |
| uncut_support_gem.txt | UncutSupportGem |
| meta_skill_gem.txt | MetaSkillGem |
| high_damage_rare_item.txt | HighDamageRareItem |
| armour_high_value_rare_item.txt | ArmourHighValueRareItem |
| wand_rare_item.txt | WandRareItem |
| normal_shield.txt | NormalShield |
| two_implicit_item.txt | TwoImplicitItem |
| two_line_one_implicit_item.txt | TwoLineOneImplicitItem |
| rare_map.txt | RareMap |
| rare_map_fake_all_props.txt | RareMapFakeAllProps |
| fractured_item.txt | FracturedItem |
| fractured_item_no_mod_marked.txt | FracturedItemNoModMarked |
| requires_one_attribute.txt | RequiresOneAttribute |
| new_explicit_type_definitions.txt | NewExplicitTypeDefinitions |
| item_all_the_modifier_types.txt | ItemAllTheModifierTypes |
| spectre_inc_spirit.txt | SpectreIncSpirit |
| unidentified_base.txt | UnidentifiedBase |
| unidentified_tier.txt | UnidentifiedTier |
| charm_quality.txt | CharmQuality |
| bow_three_augments.txt | BowThreeAugments |
| high_crit_weapon.txt | HighCritWeapon |
| blood_magic_helmet.txt | BloodMagicHelmet |

Exiled Exchange 2 is distributed under the MIT License:

```
MIT License

Copyright (c) 2020 Alexander Drozdov

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## Project fixtures

Files starting with `own_` were written for this project. Several are edited copies of the
ported texts above (and so also derive from Exiled Exchange 2):

- `own_crlf_armour_high_value_rare_item.txt`: `armour_high_value_rare_item.txt` with
  CRLF line endings (Windows/Wine clipboard). `.gitattributes` keeps line endings as-is.
- `own_plain_magic_item.txt`, `own_plain_rare_amulet.txt`,
  `own_plain_rare_body_armour.txt`, `own_plain_unique_focus.txt`: plain Ctrl+C copies (no
  advanced mod headers) of `magic_item.txt`, `new_explicit_type_definitions.txt`,
  `armour_high_value_rare_item.txt` and `unique_item.txt`.
- `own_stackable_currency.txt`: stackable currency with `Stack Size: 3/20`.
- `own_skill_gem.txt`: `meta_skill_gem.txt` with the `Item Class:` line it lacks and a
  quality line added.
- `own_unidentified_unique.txt`: unidentified unique (base of `blood_magic_helmet.txt`).
- `own_corrupted_unique.txt`: `blood_magic_helmet.txt` with a `Corrupted` section.
