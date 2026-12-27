# 非诉事项表

根据所内指南 v10.0 和原路由交接字段整理。名称是原库任务分类，不表示已安装。原字段用于选取必要资料，不代表权限或强制自动传递。

|事项|专项复核|原输入|原输出|
|---|---|---|---|
|合同起草|先确认合同提纲、立场和商定条件，交付前转合同审查|client、transaction、counterparties、risks、docs|transaction、regulations、risks、docs|
|合同审查|补入所内审查清单、偏离矩阵与缺失条款，红线交原入口|transaction、client、counterparties|transaction、regulations、risks、docs|
|法律尽职调查|引入正面事实、关联穿透、ESG 和整改清单，保留原问题编号与定级|client、transaction、counterparties、regulations|transaction、regulations、risks、docs|
|法律意见书|研究底稿转意见草稿，核实假设和引用范围，签发独立审批|risks、regulations、data_basis、workstreams、client、transaction、docs|opinion、risks、workstreams、docs|
|法律研究备忘录|按问题整理双源原文、反例、适用时点和结论，再交独立引文核验|client、transaction、regulations|regulations、risks、docs|
|合规审查|横向识别义务与证据缺口，具体行业意见转专项|client、transaction、regulations、risks|regulations、risks、opinion、docs|
|客户法律咨询|先厘清客户、事实假设及待答问题，区别内部答复和正式意见|client、transaction、counterparties|regulations、risks、docs|
|客户函告|客户名义与律所名义分流，核对落款、送达信息和授权|client、counterparties、transaction|facts、docs|
|律师函|只起草所函，核实授权、相对人、催告依据与待核事实，不发送|client、counterparties、transaction、facts、docs|claims、facts、docs|
|重大交易|按原问题号映射陈述保证、交割条件和赔偿建议，不自动承诺|client、transaction、regulations、risks|transaction、risks、opinion、docs|
|公司治理|以章程和决议版本建权限表，关联尽调治理章节|client、transaction、regulations|transaction、elements、risks、docs|
|跨境投资|分境内和目的地工作流，外法来源不足时留待当地律师核实|client、transaction、regulations|transaction、regulations、risks、docs|
|资本市场与证券合规|区分市场、板块和规则时点，公告按原文定位|client、transaction、regulations|regulations、risks、opinion、docs|
|劳动人事|按用工地和期间核事实，争议阶段交劳动仲裁|client、transaction、counterparties、risks|regulations、risks、elements、docs|
|数据合规|按数据流识别主体、用途与对外提供，区分事实与合规判断|client、transaction、regulations、workstreams|data_basis、data_compliance、regulations、risks、workstreams、docs|
|知识产权管理|权属、许可和争议分表，衔接尽调知识产权清单|client、transaction、counterparties|regulations、elements、risks、docs|
|婚姻家庭与继承|用关系图与财产证据表，隔离家庭成员个人信息|client、counterparties、transaction|client、counterparties、claims、facts、elements、docs|
|私募基金设立|核对管理人、产品及募集文件，区分计划与已办状态|client、transaction、regulations|transaction、regulations、risks、docs|
|基金设立法律意见书|由设立材料清单生成核查底稿，法律意见单独复核|client、transaction、regulations、risks|opinion、regulations、risks、docs|
|私募基金投后与退出|按协议跟踪回购、退出条件和通知事件，争议另行路由|transaction、client、regulations、opinion|opinion、transaction、risks、docs|
|资产管理与资产证券化|底层资产抽样表和现金流假设分离，保留原始凭证|client、transaction、regulations|transaction、regulations、risks、docs|
|竞争与反垄断|交易主体与业务范围先确认，计算口径和时点留待校核|client、transaction、regulations|regulations、risks、opinion、docs|
|税务|拆分交易结构和计税假设，数字由专业人员复算|transaction、client、regulations|regulations、risks、opinion、docs|
|贸易合规与经济制裁|名单、辖区和查询时点留证，无法核实时不出无命中结论|client、transaction、regulations|regulations、risks、opinion、docs|
|信托与财富管理|角色、受益权和财产安排分别核验，限制可见范围|client、transaction、regulations|transaction、risks、docs|
|建设工程与房地产|项目节点、证照和价款证据逐笔对应|client、transaction、counterparties|transaction、regulations、risks、docs|
|反腐败与反商业贿赂|分开线索、访谈和查证事实，限制调查材料流转|client、transaction、counterparties|regulations、risks、docs|
|环境与ESG|将环境、社会和治理分项核对，衔接尽调第九章及专项附表|client、transaction、regulations|regulations、risks、opinion、docs|
|人工智能合规|保留服务场景分流，法规与备案状态重新核源，数据和权利问题另分流|data_basis、transaction、regulations、docs|ai_compliance、risks、opinion、workstreams、docs|
|银行与保险|分贷款与保单资料，区分合同规则与监管要求|client、transaction、regulations|regulations、risks、opinion、docs|
|医疗健康与生命科学|先分产品和业务阶段，证照实时核对，样本移除个人数据|data_basis、transaction、regulations、docs|healthcare、risks、opinion、workstreams、docs|
|国资国企与产权交易|核查产权链、决策和交易凭证，缺件转补查|client、transaction、regulations、risks、docs|transaction、regulations、risks、opinion、docs|
|反舞弊与刑事风控|保留线索来源和调查授权，刑事程序与内部调查分开|client、transaction、counterparties、regulations、docs|risks、opinion、docs、workstreams|
|文化传媒、体育与娱乐|按权利链和适用行业组织合同，争议路径单独核实|client、transaction、regulations、counterparties、docs|transaction、regulations、risks、docs|
|行政监管调查应对|记录机关、事件、时限和材料范围，专项实体分析另交负责技能|client、transaction、regulations、workstreams|regulations、risks、workstreams、docs|
