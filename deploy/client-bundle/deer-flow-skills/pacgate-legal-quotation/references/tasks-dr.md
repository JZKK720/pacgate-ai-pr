# 争议解决事项表

根据所内指南 v10.0 和原路由交接字段整理。名称是原库任务分类，不表示已安装。原字段用于选取必要资料，不代表权限或强制自动传递。

|事项|专项复核|原输入|原输出|
|---|---|---|---|
|民事起诉状|逐项关联诉请、要件、证据和缺口，内部分解表与诉状分离|parties、facts、evidence、legal_research|claims、facts、evidence、docs|
|民事答辩状|分开承认、否认与抗辩，切换被告立场前重新确认委托|claims、facts、evidence、parties|facts、legal_research、docs|
|民事反诉状|先列与本诉的关联、独立请求和材料缺口，区别抵销抗辩|claims、facts、evidence、parties|claims、facts、docs|
|民事上诉状|原判具体段落对应上诉请求与纠错理由，核对裁判版本|claims、facts、evidence、proceedings|claims、facts、legal_research、docs|
|民事二审答辩状|按上诉理由逐项回应，禁止沿用上诉方策略|claims、facts、evidence、proceedings|legal_research、docs|
|民事再审申请书|先查原裁判与拟申请事由，保留新材料来源和取得时间|claims、facts、evidence、proceedings|claims、facts、legal_research、docs|
|民事代理词|接收证据编号和质证记录，分开法庭已查明与单方陈述|claims、facts、evidence、legal_research、docs|facts、legal_research、docs|
|民事保全申请|请求数额与财产线索分列，核查担保和权属材料|claims、facts、evidence、parties|proceedings、execution_basis、docs|
|保全解除申请|定位原保全文书、标的、范围和解除理由|proceedings、execution_basis、facts、parties、claims|proceedings、docs|
|再审答辩状|逐项映射再审理由、原审认定和反驳材料|claims、facts、evidence、proceedings|legal_research、docs|
|刑事辩护词|按指控事实关联卷宗页码和反证，分隔定罪与量刑意见|criminal、facts、evidence、claims|criminal、legal_research、docs|
|刑事上诉状|核实上诉主体、原判与争议部分，不混用民事模板|criminal、facts、evidence、proceedings|criminal、legal_research、docs|
|取保候审申请书|绑定当前阶段与申请主体，支持材料逐项定位|criminal、facts、parties、evidence|criminal、facts、docs|
|羁押必要性审查申请书|列出状态变化和证明附件，限制涉案个人信息使用|criminal、facts、evidence、proceedings|criminal、facts、docs|
|不予逮捕意见书|按阶段识别受文机关，逐项列明证据和替代措施|criminal、facts、evidence|legal_research、risks、docs|
|不予起诉法律意见书|区分建议路径与所需证明，保留办案阶段|criminal、facts、evidence|legal_research、risks、docs|
|刑事控告|由涉嫌事实链接证据，区分指控、推断和已核事实|facts、evidence、parties|facts、evidence、criminal、docs|
|行政起诉状|确认起诉方和被诉行为，分离复议与诉讼时间线|administrative、facts、evidence|administrative、claims、facts、docs|
|行政答辩状|以机关视角列依据和程序材料，切换相对人须另建上下文|administrative、claims、facts、evidence|legal_research、docs|
|行政上诉状|以原判和上诉主体重新建表，不继承对方答辩底稿|administrative、claims、facts、evidence、proceedings|administrative、claims、facts、legal_research、docs|
|行政复议申请书|按行政行为核对送达材料与请求，期限由律师确认|administrative、facts、evidence|administrative、claims、facts、docs|
|行政二审答辩状|逐项回应上诉请求，回链一审卷宗和程序材料|administrative、claims、facts、proceedings|legal_research、docs|
|执行程序文书|先分执行申请、异议等具体用途，再限定所附文书|execution_basis、proceedings、docs、parties|execution_basis、proceedings、docs|
|执行财产追踪|财产线索与已证实权属分栏，仅用获授权资料|execution_basis、proceedings、parties|execution_basis、proceedings、docs、risks|
|破产申请|按申请人立场核对主体资料和证明清单|parties、claims、facts、execution_basis、evidence、legal_research|proceedings、claims、facts、legal_research、docs|
|债权申报|拆分本金、利息、担保和截止日，保留金额计算底稿|parties、claims、facts、evidence|claims、evidence、docs|
|重整计划草案|分离假设、分组、清偿方案和已批准事项，核算另验|claims、facts、execution_basis、proceedings|claims、proceedings、execution_basis、docs|
|破产管理人文书|管理人履职单独建角色，禁止继承债权人单方立场|—|—|
|仲裁申请书|仲裁条款原文、机构与请求分别校验，核实适用规则版本|parties、facts、evidence|claims、facts、docs|
|仲裁答辩书|按仲裁请求组织抗辩，单列程序异议|parties、claims、facts、evidence|facts、legal_research、risks、docs|
|仲裁反请求申请书|独立核对反请求、授权和关联材料|claims、facts、evidence、parties|claims、facts、docs|
|仲裁裁决书|只用于内部模拟，标明模拟身份，不生成真实签章|parties、claims、facts、evidence、legal_research|claims、facts、evidence、legal_research、proceedings、docs|
|涉外仲裁与跨境承认执行|分开仲裁地、执行地和文书类型，外法覆盖缺口转人工|execution_basis、crossborder_arbitration、parties、docs|execution_basis、crossborder_arbitration、proceedings、docs|
|劳动争议仲裁文书|区分申请、答辩与反申请，用工时间线与工资底稿分列|parties、facts、evidence、legal_research|claims、facts、evidence、docs|
|证据管理|先做证据目录与质证底稿，保留页码、证明对象、反证和缺件|claims、facts、evidence、parties|evidence、docs|
|程序申请|先确定程序阶段、具体请求与受文方，再选择模板|proceedings、claims、facts、execution_basis|proceedings、docs|
