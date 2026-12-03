// 模块级 hvigorfile
import { hapTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';

const DY_ABILITY = 'DyAbility';
const DY_PACKAGE = 'dy';
const DY_PERMISSION = 'ohos.permission.KEEP_BACKGROUND_RUNNING';

// 只有 private 变体（工程配置里名为 default）包含 Dy。module.json5 无法按 product 覆盖，
// 只能在配置阶段编程式剔除 DyAbility 声明；声明移除后 DyAbility.ets 不再进入编译入口图，
// dy HAR 随之不被引用。判据取「非 default 即剔除」，将来新增变体默认不含 Dy。
// getContext 返回 any，故此处不引入 @ohos/hvigor 的类型声明。
function privateOnlyVariant() {
  return {
    pluginId: 'loki-private-only-variant',
    apply(node: any): void {
      const context = node.getContext(OhosPluginId.OHOS_HAP_PLUGIN);
      let productName = '';
      context.targets((target: any): void => {
        productName = target.getCurrentProduct().getProductName();
      });
      if (productName === 'default') {
        return;
      }
      const moduleJson = context.getModuleJsonOpt();
      moduleJson.module.abilities = (moduleJson.module.abilities ?? [])
        .filter((ability: any) => ability.name !== DY_ABILITY);
      // buildOption.removePermissions 只摘 HAR/HSP 依赖带入的权限，本模块声明的会被显式跳过，
      // 所以只服务于 Dy 的后台权限也只能在这里删。
      moduleJson.module.requestPermissions = (moduleJson.module.requestPermissions ?? [])
        .filter((permission: any) => permission.name !== DY_PERMISSION);
      context.setModuleJsonOpt(moduleJson);
      // 以最终结果为准校验，剔除失败必须让构建中断，不能产出含 Dy 的商店包
      const merged = context.getModuleJsonOpt().module;
      if (merged.abilities.some((ability: any) => ability.name === DY_ABILITY)
        || merged.requestPermissions.some((permission: any) => permission.name === DY_PERMISSION)) {
        throw new Error(`${productName} 变体剔除 ${DY_ABILITY} 声明失败`);
      }
      const dependencies = context.getDependenciesOpt();
      if (dependencies && DY_PACKAGE in dependencies) {
        delete dependencies[DY_PACKAGE];
        context.setDependenciesOpt(dependencies);
      }
      console.log(`[loki-private-only-variant] ${productName} 变体已剔除 ${DY_ABILITY} 声明、`
        + `${DY_PERMISSION} 权限与 ${DY_PACKAGE} 依赖`);
    }
  };
}

export default {
  system: hapTasks,
  plugins: [privateOnlyVariant()]
}
