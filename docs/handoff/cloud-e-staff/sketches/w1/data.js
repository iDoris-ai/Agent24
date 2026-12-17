// W1 线框草图共用数据 —— 全部为合成数据（标识带 SYN），无真实公司、人名或联系方式。
// 来源文件（contracts/task/examples/，本文件由脚本自下列 YAML 逐字段生成，未手工改动）：
//   awaiting_approval.assistant.yaml -> tsk_SYN_20261214_0005
//   awaiting_approval.staff.yaml -> tsk_SYN_20261214_0006
//   rejected.assistant.yaml -> tsk_SYN_20261214_0004
//   rejected.staff.yaml -> tsk_SYN_20261214_0003
//   revoked.assistant.yaml -> tsk_SYN_20261214_0007
//   revoked.staff.yaml -> tsk_SYN_20261214_0008
//   success.assistant.yaml -> tsk_SYN_20261214_0001
//   success.staff.yaml -> tsk_SYN_20261214_0002
// W1_TASKS 与上述 YAML 的逐字段一致性由一次性比对脚本核对（脚本不在仓库内）。
// 文件末尾的 W1_ROLE、W1_LABELS 不是任务单数据，来源见各自注释。
// 品牌资料正文见 samples/w1/orgs/org_SYN_A.brand.yaml（doc_version: brand_SYN_A@v3）。

const W1_TASKS = [
  {
    "schema_version": "estaff.task/0.1",
    "task_id": "tsk_SYN_20261214_0001",
    "idempotency_key": "line:bnd_SYN_A:whevt_SYN_01HXYZ",
    "organization": {
      "id": "org_SYN_A",
      "name": "合成培训机构 SYN-A"
    },
    "project": "prj_SYN_weekend_enroll",
    "role": {
      "id": "mint_SYN.graphic-design-intern",
      "executor": "svc_mint_SYN"
    },
    "delegation_mode": "assistant",
    "source": {
      "channel": "line",
      "binding_id": "bnd_SYN_A",
      "platform_event_id": "whevt_SYN_01HXYZ",
      "inputs": [
        "photo:att_SYN_01",
        "text:做个周末招生海报"
      ]
    },
    "knowledge_version": {
      "profile": "brand_SYN_A@v3",
      "reviewed_until": "2027-01-31"
    },
    "deliverable": {
      "type": "poster_draft",
      "version": 1,
      "rework_count": 0,
      "purpose": "line_weekend_enrollment",
      "langs": [
        "zh",
        "th"
      ],
      "variants": 3,
      "image": "draft",
      "references": [
        "brand_SYN_A@v3",
        "photo:att_SYN_01"
      ],
      "layout_ref": "layout_SYN_01_v1",
      "copy": [
        {
          "zh": "周末英语体验课开放报名",
          "th": "เปิดรับสมัครคลาสทดลองภาษาอังกฤษสุดสัปดาห์"
        },
        {
          "zh": "周六一起来练英语",
          "th": "วันเสาร์มาฝึกภาษาอังกฤษด้วยกัน"
        },
        {
          "zh": "这个周末用英语讲故事",
          "th": "สุดสัปดาห์นี้มาเล่านิทานเป็นภาษาอังกฤษกัน"
        }
      ],
      "checks": [
        "发布前确认剩余名额"
      ]
    },
    "event_date": "2026-12-19",
    "missing_facts": [],
    "processing_location": {
      "required": "local_only",
      "attested": "loopback"
    },
    "budget": {
      "cap": 20.0,
      "currency": "THB",
      "spent": 1.25,
      "source": "platform_trial"
    },
    "approver": {
      "publish": "usr_SYN_mali"
    },
    "handoff": {
      "assistant_to": "usr_SYN_designer"
    },
    "state": "approved",
    "model_calls": [
      {
        "request_id": "req_SYN_01_1",
        "idoris_record_id": "rec_SYN_01_1",
        "attempt": 1,
        "version": 1,
        "model": "mdl_SYN_bilingual",
        "status": "completed",
        "served_by": "loopback",
        "usage": {
          "tokens": 480,
          "source": "gateway_receipt"
        },
        "cost": {
          "amount": 1.25,
          "source": "gateway_receipt"
        }
      }
    ],
    "audit": [
      {
        "at": "2026-12-14T09:00:00+07:00",
        "event": "received",
        "actor": "svc_task_SYN_A",
        "to": "awaiting_input",
        "version": 1,
        "note": "已核对商户、品牌版本和 LINE 规格。指派设计师推进。"
      },
      {
        "at": "2026-12-14T09:05:00+07:00",
        "event": "requested_date",
        "actor": "svc_mint_SYN",
        "to": "awaiting_input",
        "version": 1,
        "note": "向店主追问活动日期。"
      },
      {
        "at": "2026-12-14T09:10:00+07:00",
        "event": "date_provided",
        "actor": "bridge_SYN_line",
        "to": "drafting",
        "version": 1,
        "note": "店主补齐活动日期 2026-12-19。"
      },
      {
        "at": "2026-12-14T09:15:00+07:00",
        "event": "handed_off",
        "actor": "svc_mint_SYN",
        "to": "drafting",
        "version": 1,
        "note": "已核准素材和排版工具。版面图、中泰文案和待核项交给设计师。"
      },
      {
        "at": "2026-12-14T09:20:00+07:00",
        "event": "submitted",
        "actor": "usr_SYN_designer",
        "to": "awaiting_approval",
        "version": 1,
        "note": "设计师核对后提交给市场负责人。"
      },
      {
        "at": "2026-12-14T09:25:00+07:00",
        "event": "approved",
        "actor": "usr_SYN_mali",
        "to": "approved",
        "version": 1,
        "purpose": "line_weekend_enrollment",
        "note": "仅批准本版用于 LINE 周末招生。尚未发送或发布。"
      }
    ]
  },
  {
    "schema_version": "estaff.task/0.1",
    "task_id": "tsk_SYN_20261214_0002",
    "idempotency_key": "line:bnd_SYN_A:whevt_SYN_02",
    "organization": {
      "id": "org_SYN_A",
      "name": "合成培训机构 SYN-A"
    },
    "project": "prj_SYN_weekend_enroll",
    "role": {
      "id": "mint_SYN.graphic-design-intern",
      "executor": "svc_mint_SYN"
    },
    "delegation_mode": "staff",
    "source": {
      "channel": "line",
      "binding_id": "bnd_SYN_A",
      "platform_event_id": "whevt_SYN_02",
      "inputs": [
        "photo:att_SYN_01",
        "text:做个周末招生海报"
      ]
    },
    "knowledge_version": {
      "profile": "brand_SYN_A@v3",
      "reviewed_until": "2027-01-31"
    },
    "deliverable": {
      "type": "poster_draft",
      "version": 1,
      "rework_count": 0,
      "purpose": "line_weekend_enrollment",
      "langs": [
        "zh",
        "th"
      ],
      "variants": 3,
      "image": "draft",
      "references": [
        "brand_SYN_A@v3",
        "photo:att_SYN_01"
      ],
      "layout_ref": "layout_SYN_02_v1",
      "copy": [
        {
          "zh": "周末英语体验课开放报名",
          "th": "เปิดรับสมัครคลาสทดลองภาษาอังกฤษสุดสัปดาห์"
        },
        {
          "zh": "周六一起来练英语",
          "th": "วันเสาร์มาฝึกภาษาอังกฤษด้วยกัน"
        },
        {
          "zh": "这个周末用英语讲故事",
          "th": "สุดสัปดาห์นี้มาเล่านิทานเป็นภาษาอังกฤษกัน"
        }
      ],
      "checks": [
        "发布前确认剩余名额"
      ]
    },
    "event_date": "2026-12-19",
    "missing_facts": [],
    "processing_location": {
      "required": "local_only",
      "attested": "loopback"
    },
    "budget": {
      "cap": 20.0,
      "currency": "THB",
      "spent": 1.25,
      "source": "platform_trial"
    },
    "approver": {
      "publish": "usr_SYN_mali"
    },
    "handoff": {
      "staff_owner": "svc_mint_SYN"
    },
    "state": "approved",
    "model_calls": [
      {
        "request_id": "req_SYN_02_1",
        "idoris_record_id": "rec_SYN_02_1",
        "attempt": 2,
        "version": 1,
        "model": "mdl_SYN_bilingual",
        "status": "completed",
        "served_by": "loopback",
        "usage": {
          "tokens": 480,
          "source": "gateway_receipt"
        },
        "cost": {
          "amount": 1.25,
          "source": "gateway_receipt"
        }
      }
    ],
    "audit": [
      {
        "at": "2026-12-14T09:00:00+07:00",
        "event": "received",
        "actor": "svc_task_SYN_A",
        "to": "awaiting_input",
        "version": 1,
        "note": "已核对商户、品牌版本和 LINE 规格。岗位负责跟进。"
      },
      {
        "at": "2026-12-14T09:05:00+07:00",
        "event": "requested_date",
        "actor": "svc_mint_SYN",
        "to": "awaiting_input",
        "version": 1,
        "note": "向店主追问活动日期。"
      },
      {
        "at": "2026-12-14T09:10:00+07:00",
        "event": "date_provided",
        "actor": "bridge_SYN_line",
        "to": "drafting",
        "version": 1,
        "note": "店主补齐活动日期 2026-12-19。"
      },
      {
        "at": "2026-12-14T09:15:00+07:00",
        "event": "submitted",
        "actor": "svc_mint_SYN",
        "to": "awaiting_approval",
        "version": 1,
        "note": "素材和排版工具已核准。岗位提交版面图、中泰文案和待核项。"
      },
      {
        "at": "2026-12-14T09:20:00+07:00",
        "event": "reminded",
        "actor": "svc_mint_SYN",
        "to": "awaiting_approval",
        "version": 1,
        "note": "岗位提醒市场负责人审稿。"
      },
      {
        "at": "2026-12-14T09:25:00+07:00",
        "event": "approved",
        "actor": "usr_SYN_mali",
        "to": "approved",
        "version": 1,
        "purpose": "line_weekend_enrollment",
        "note": "仅批准本版用于 LINE 周末招生。尚未发送或发布。"
      }
    ]
  },
  {
    "schema_version": "estaff.task/0.1",
    "task_id": "tsk_SYN_20261214_0003",
    "idempotency_key": "line:bnd_SYN_B:whevt_SYN_03",
    "organization": {
      "id": "org_SYN_B",
      "name": "合成烘焙教室 SYN-B"
    },
    "project": "prj_SYN_weekend_enroll",
    "role": {
      "id": "mint_SYN.graphic-design-intern",
      "executor": "svc_mint_SYN"
    },
    "delegation_mode": "staff",
    "source": {
      "channel": "line",
      "binding_id": "bnd_SYN_B",
      "platform_event_id": "whevt_SYN_03",
      "inputs": [
        "photo:att_SYN_01",
        "text:做个周末招生海报"
      ]
    },
    "knowledge_version": {
      "profile": "brand_SYN_B@v1",
      "reviewed_until": "2027-02-28"
    },
    "deliverable": {
      "type": "poster_draft",
      "version": 1,
      "rework_count": 0,
      "purpose": "line_weekend_enrollment",
      "langs": [
        "zh",
        "th"
      ],
      "variants": 3,
      "image": "pending",
      "references": []
    },
    "event_date": null,
    "missing_facts": [
      "event_date"
    ],
    "processing_location": {
      "required": "local_only",
      "attested": null
    },
    "budget": {
      "cap": 20.0,
      "currency": "THB",
      "spent": 0.0,
      "source": "platform_trial"
    },
    "approver": {
      "publish": "usr_SYN_beau"
    },
    "handoff": {
      "staff_owner": "svc_mint_SYN"
    },
    "state": "rejected",
    "reason_code": "cross_organization",
    "model_calls": [],
    "audit": [
      {
        "at": "2026-12-14T09:00:00+07:00",
        "event": "rejected",
        "actor": "svc_task_SYN_B",
        "to": "rejected",
        "version": 1,
        "note": "绑定属于 org_SYN_B。目标岗位属于 org_SYN_A，准入拒绝。"
      }
    ]
  },
  {
    "schema_version": "estaff.task/0.1",
    "task_id": "tsk_SYN_20261214_0004",
    "idempotency_key": "line:bnd_SYN_A:whevt_SYN_04",
    "organization": {
      "id": "org_SYN_A",
      "name": "合成培训机构 SYN-A"
    },
    "project": "prj_SYN_weekend_enroll",
    "role": {
      "id": "mint_SYN.graphic-design-intern",
      "executor": "svc_mint_SYN"
    },
    "delegation_mode": "assistant",
    "source": {
      "channel": "line",
      "binding_id": "bnd_SYN_A",
      "platform_event_id": "whevt_SYN_04",
      "inputs": [
        "photo:att_SYN_01",
        "text:做个周末招生海报"
      ]
    },
    "knowledge_version": {
      "profile": "brand_SYN_A@v3",
      "reviewed_until": "2027-01-31"
    },
    "deliverable": {
      "type": "poster_draft",
      "version": 1,
      "rework_count": 0,
      "purpose": "line_weekend_enrollment",
      "langs": [
        "zh",
        "th"
      ],
      "variants": 3,
      "image": "pending",
      "references": []
    },
    "event_date": "2026-12-19",
    "missing_facts": [],
    "processing_location": {
      "required": "local_only",
      "attested": null
    },
    "budget": {
      "cap": 20.0,
      "currency": "THB",
      "spent": 0.0,
      "source": "platform_trial"
    },
    "approver": {
      "publish": "usr_SYN_mali"
    },
    "handoff": {
      "assistant_to": "usr_SYN_designer"
    },
    "state": "rejected",
    "reason_code": "budget_exceeded",
    "model_calls": [],
    "audit": [
      {
        "at": "2026-12-14T09:00:00+07:00",
        "event": "received",
        "actor": "svc_task_SYN_A",
        "to": "awaiting_input",
        "version": 1,
        "note": "已核对商户、品牌版本和 LINE 规格。指派设计师推进。"
      },
      {
        "at": "2026-12-14T09:05:00+07:00",
        "event": "requested_date",
        "actor": "svc_mint_SYN",
        "to": "awaiting_input",
        "version": 1,
        "note": "向店主追问活动日期。"
      },
      {
        "at": "2026-12-14T09:10:00+07:00",
        "event": "date_provided",
        "actor": "bridge_SYN_line",
        "to": "drafting",
        "version": 1,
        "note": "店主补齐活动日期 2026-12-19。"
      },
      {
        "at": "2026-12-14T09:15:00+07:00",
        "event": "rejected",
        "actor": "svc_task_SYN_A",
        "to": "rejected",
        "version": 1,
        "note": "预计模型费 21 THB，超过上限 20 THB。未发起调用。"
      }
    ]
  },
  {
    "schema_version": "estaff.task/0.1",
    "task_id": "tsk_SYN_20261214_0005",
    "idempotency_key": "line:bnd_SYN_A:whevt_SYN_05",
    "organization": {
      "id": "org_SYN_A",
      "name": "合成培训机构 SYN-A"
    },
    "project": "prj_SYN_weekend_enroll",
    "role": {
      "id": "mint_SYN.graphic-design-intern",
      "executor": "svc_mint_SYN"
    },
    "delegation_mode": "assistant",
    "source": {
      "channel": "line",
      "binding_id": "bnd_SYN_A",
      "platform_event_id": "whevt_SYN_05",
      "inputs": [
        "photo:att_SYN_01",
        "text:做个周末招生海报"
      ]
    },
    "knowledge_version": {
      "profile": "brand_SYN_A@v3",
      "reviewed_until": "2027-01-31"
    },
    "deliverable": {
      "type": "poster_draft",
      "version": 1,
      "rework_count": 0,
      "purpose": "line_weekend_enrollment",
      "langs": [
        "zh",
        "th"
      ],
      "variants": 3,
      "image": "draft",
      "references": [
        "brand_SYN_A@v3",
        "photo:att_SYN_01"
      ],
      "layout_ref": "layout_SYN_05_v1",
      "copy": [
        {
          "zh": "周末英语体验课开放报名",
          "th": "เปิดรับสมัครคลาสทดลองภาษาอังกฤษสุดสัปดาห์"
        },
        {
          "zh": "周六一起来练英语",
          "th": "วันเสาร์มาฝึกภาษาอังกฤษด้วยกัน"
        },
        {
          "zh": "这个周末用英语讲故事",
          "th": "สุดสัปดาห์นี้มาเล่านิทานเป็นภาษาอังกฤษกัน"
        }
      ],
      "checks": [
        "发布前确认剩余名额"
      ]
    },
    "event_date": "2026-12-19",
    "missing_facts": [],
    "processing_location": {
      "required": "local_only",
      "attested": "loopback"
    },
    "budget": {
      "cap": 20.0,
      "currency": "THB",
      "spent": 1.25,
      "source": "platform_trial"
    },
    "approver": {
      "publish": "usr_SYN_mali"
    },
    "handoff": {
      "assistant_to": "usr_SYN_designer"
    },
    "state": "awaiting_approval",
    "model_calls": [
      {
        "request_id": "req_SYN_05_1",
        "idoris_record_id": "rec_SYN_05_1",
        "attempt": 1,
        "version": 1,
        "model": "mdl_SYN_bilingual",
        "status": "completed",
        "served_by": "loopback",
        "usage": {
          "tokens": 480,
          "source": "gateway_receipt"
        },
        "cost": {
          "amount": 1.25,
          "source": "gateway_receipt"
        }
      }
    ],
    "audit": [
      {
        "at": "2026-12-14T09:00:00+07:00",
        "event": "received",
        "actor": "svc_task_SYN_A",
        "to": "awaiting_input",
        "version": 1,
        "note": "已核对商户、品牌版本和 LINE 规格。指派设计师推进。"
      },
      {
        "at": "2026-12-14T09:05:00+07:00",
        "event": "requested_date",
        "actor": "svc_mint_SYN",
        "to": "awaiting_input",
        "version": 1,
        "note": "向店主追问活动日期。"
      },
      {
        "at": "2026-12-14T09:10:00+07:00",
        "event": "date_provided",
        "actor": "bridge_SYN_line",
        "to": "drafting",
        "version": 1,
        "note": "店主补齐活动日期 2026-12-19。"
      },
      {
        "at": "2026-12-14T09:15:00+07:00",
        "event": "handed_off",
        "actor": "svc_mint_SYN",
        "to": "drafting",
        "version": 1,
        "note": "已核准素材和排版工具。版面图、中泰文案和待核项交给设计师。"
      },
      {
        "at": "2026-12-14T09:20:00+07:00",
        "event": "submitted",
        "actor": "usr_SYN_designer",
        "to": "awaiting_approval",
        "version": 1,
        "note": "设计师核对后提交给市场负责人。"
      }
    ]
  },
  {
    "schema_version": "estaff.task/0.1",
    "task_id": "tsk_SYN_20261214_0006",
    "idempotency_key": "line:bnd_SYN_A:whevt_SYN_06",
    "organization": {
      "id": "org_SYN_A",
      "name": "合成培训机构 SYN-A"
    },
    "project": "prj_SYN_weekend_enroll",
    "role": {
      "id": "mint_SYN.graphic-design-intern",
      "executor": "svc_mint_SYN"
    },
    "delegation_mode": "staff",
    "source": {
      "channel": "line",
      "binding_id": "bnd_SYN_A",
      "platform_event_id": "whevt_SYN_06",
      "inputs": [
        "photo:att_SYN_01",
        "text:做个周末招生海报"
      ]
    },
    "knowledge_version": {
      "profile": "brand_SYN_A@v3",
      "reviewed_until": "2027-01-31"
    },
    "deliverable": {
      "type": "poster_draft",
      "version": 2,
      "rework_count": 1,
      "purpose": "line_weekend_enrollment",
      "langs": [
        "zh",
        "th"
      ],
      "variants": 3,
      "image": "draft",
      "references": [
        "brand_SYN_A@v3",
        "photo:att_SYN_01"
      ],
      "layout_ref": "layout_SYN_06_v2",
      "copy": [
        {
          "zh": "12 月 19 日｜周末英语体验课开放报名",
          "th": "19 ธันวาคม | เปิดรับสมัครคลาสทดลองภาษาอังกฤษสุดสัปดาห์"
        },
        {
          "zh": "12 月 19 日｜周六一起来练英语",
          "th": "19 ธันวาคม | วันเสาร์มาฝึกภาษาอังกฤษด้วยกัน"
        },
        {
          "zh": "12 月 19 日｜这个周末用英语讲故事",
          "th": "19 ธันวาคม | สุดสัปดาห์นี้มาเล่านิทานเป็นภาษาอังกฤษกัน"
        }
      ],
      "checks": [
        "发布前确认剩余名额"
      ]
    },
    "event_date": "2026-12-19",
    "missing_facts": [],
    "processing_location": {
      "required": "local_only",
      "attested": "loopback"
    },
    "budget": {
      "cap": 20.0,
      "currency": "THB",
      "spent": 2.0,
      "source": "platform_trial"
    },
    "approver": {
      "publish": "usr_SYN_mali"
    },
    "handoff": {
      "staff_owner": "svc_mint_SYN"
    },
    "state": "awaiting_approval",
    "model_calls": [
      {
        "request_id": "req_SYN_06_1",
        "idoris_record_id": "rec_SYN_06_1",
        "attempt": 1,
        "version": 1,
        "model": "mdl_SYN_bilingual",
        "status": "completed",
        "served_by": "loopback",
        "usage": {
          "tokens": 480,
          "source": "gateway_receipt"
        },
        "cost": {
          "amount": 1.25,
          "source": "gateway_receipt"
        }
      },
      {
        "request_id": "req_SYN_06_2",
        "idoris_record_id": "rec_SYN_06_2",
        "attempt": 1,
        "version": 2,
        "model": "mdl_SYN_bilingual",
        "status": "completed",
        "served_by": "loopback",
        "usage": {
          "tokens": 260,
          "source": "gateway_receipt"
        },
        "cost": {
          "amount": 0.75,
          "source": "gateway_receipt"
        }
      }
    ],
    "audit": [
      {
        "at": "2026-12-14T09:00:00+07:00",
        "event": "received",
        "actor": "svc_task_SYN_A",
        "to": "awaiting_input",
        "version": 1,
        "note": "已核对商户、品牌版本和 LINE 规格。岗位负责跟进。"
      },
      {
        "at": "2026-12-14T09:05:00+07:00",
        "event": "requested_date",
        "actor": "svc_mint_SYN",
        "to": "awaiting_input",
        "version": 1,
        "note": "向店主追问活动日期。"
      },
      {
        "at": "2026-12-14T09:10:00+07:00",
        "event": "date_provided",
        "actor": "bridge_SYN_line",
        "to": "drafting",
        "version": 1,
        "note": "店主补齐活动日期 2026-12-19。"
      },
      {
        "at": "2026-12-14T09:15:00+07:00",
        "event": "submitted",
        "actor": "svc_mint_SYN",
        "to": "awaiting_approval",
        "version": 1,
        "note": "素材和排版工具已核准。岗位提交版面图、中泰文案和待核项。"
      },
      {
        "at": "2026-12-14T09:20:00+07:00",
        "event": "returned",
        "actor": "usr_SYN_mali",
        "to": "drafting",
        "version": 1,
        "note": "请在中泰标题里都写明日期。"
      },
      {
        "at": "2026-12-14T09:25:00+07:00",
        "event": "submitted",
        "actor": "svc_mint_SYN",
        "to": "awaiting_approval",
        "version": 2,
        "note": "岗位已补齐双语标题日期，重新送审。"
      },
      {
        "at": "2026-12-14T09:30:00+07:00",
        "event": "reminded",
        "actor": "svc_mint_SYN",
        "to": "awaiting_approval",
        "version": 2,
        "note": "岗位提醒市场负责人审稿。"
      }
    ]
  },
  {
    "schema_version": "estaff.task/0.1",
    "task_id": "tsk_SYN_20261214_0007",
    "idempotency_key": "line:bnd_SYN_A:whevt_SYN_07",
    "organization": {
      "id": "org_SYN_A",
      "name": "合成培训机构 SYN-A"
    },
    "project": "prj_SYN_weekend_enroll",
    "role": {
      "id": "mint_SYN.graphic-design-intern",
      "executor": "svc_mint_SYN"
    },
    "delegation_mode": "assistant",
    "source": {
      "channel": "line",
      "binding_id": "bnd_SYN_A",
      "platform_event_id": "whevt_SYN_07",
      "inputs": [
        "photo:att_SYN_01",
        "text:做个周末招生海报"
      ]
    },
    "knowledge_version": {
      "profile": "brand_SYN_A@v3",
      "reviewed_until": "2027-01-31"
    },
    "deliverable": {
      "type": "poster_draft",
      "version": 1,
      "rework_count": 0,
      "purpose": "line_weekend_enrollment",
      "langs": [
        "zh",
        "th"
      ],
      "variants": 3,
      "image": "draft",
      "references": [
        "brand_SYN_A@v3",
        "photo:att_SYN_01"
      ],
      "layout_ref": "layout_SYN_07_v1",
      "copy": [
        {
          "zh": "周末英语体验课开放报名",
          "th": "เปิดรับสมัครคลาสทดลองภาษาอังกฤษสุดสัปดาห์"
        },
        {
          "zh": "周六一起来练英语",
          "th": "วันเสาร์มาฝึกภาษาอังกฤษด้วยกัน"
        },
        {
          "zh": "这个周末用英语讲故事",
          "th": "สุดสัปดาห์นี้มาเล่านิทานเป็นภาษาอังกฤษกัน"
        }
      ],
      "checks": [
        "发布前确认剩余名额"
      ]
    },
    "event_date": "2026-12-19",
    "missing_facts": [],
    "processing_location": {
      "required": "local_only",
      "attested": "loopback"
    },
    "budget": {
      "cap": 20.0,
      "currency": "THB",
      "spent": 1.25,
      "source": "platform_trial"
    },
    "approver": {
      "publish": "usr_SYN_mali"
    },
    "handoff": {
      "assistant_to": "usr_SYN_designer"
    },
    "state": "revoked",
    "revocation_source": "admin_cancelled",
    "model_calls": [
      {
        "request_id": "req_SYN_07_1",
        "idoris_record_id": "rec_SYN_07_1",
        "attempt": 1,
        "version": 1,
        "model": "mdl_SYN_bilingual",
        "status": "completed",
        "served_by": "loopback",
        "usage": {
          "tokens": 480,
          "source": "gateway_receipt"
        },
        "cost": {
          "amount": 1.25,
          "source": "gateway_receipt"
        }
      }
    ],
    "audit": [
      {
        "at": "2026-12-14T09:00:00+07:00",
        "event": "received",
        "actor": "svc_task_SYN_A",
        "to": "awaiting_input",
        "version": 1,
        "note": "已核对商户、品牌版本和 LINE 规格。指派设计师推进。"
      },
      {
        "at": "2026-12-14T09:05:00+07:00",
        "event": "requested_date",
        "actor": "svc_mint_SYN",
        "to": "awaiting_input",
        "version": 1,
        "note": "向店主追问活动日期。"
      },
      {
        "at": "2026-12-14T09:10:00+07:00",
        "event": "date_provided",
        "actor": "bridge_SYN_line",
        "to": "drafting",
        "version": 1,
        "note": "店主补齐活动日期 2026-12-19。"
      },
      {
        "at": "2026-12-14T09:15:00+07:00",
        "event": "handed_off",
        "actor": "svc_mint_SYN",
        "to": "drafting",
        "version": 1,
        "note": "已核准素材和排版工具。版面图、中泰文案和待核项交给设计师。"
      },
      {
        "at": "2026-12-14T09:20:00+07:00",
        "event": "revoked",
        "actor": "svc_task_SYN_A",
        "to": "revoked",
        "version": 1,
        "follow_up_stopped": true,
        "note": "设计师已接稿。管理员取消任务，停止调度，保留交接记录。"
      }
    ]
  },
  {
    "schema_version": "estaff.task/0.1",
    "task_id": "tsk_SYN_20261214_0008",
    "idempotency_key": "line:bnd_SYN_A:whevt_SYN_08",
    "organization": {
      "id": "org_SYN_A",
      "name": "合成培训机构 SYN-A"
    },
    "project": "prj_SYN_weekend_enroll",
    "role": {
      "id": "mint_SYN.graphic-design-intern",
      "executor": "svc_mint_SYN"
    },
    "delegation_mode": "staff",
    "source": {
      "channel": "line",
      "binding_id": "bnd_SYN_A",
      "platform_event_id": "whevt_SYN_08",
      "inputs": [
        "photo:att_SYN_01",
        "text:做个周末招生海报"
      ]
    },
    "knowledge_version": {
      "profile": "brand_SYN_A@v3",
      "reviewed_until": "2027-01-31"
    },
    "deliverable": {
      "type": "poster_draft",
      "version": 1,
      "rework_count": 0,
      "purpose": "line_weekend_enrollment",
      "langs": [
        "zh",
        "th"
      ],
      "variants": 3,
      "image": "pending",
      "references": []
    },
    "event_date": "2026-12-19",
    "missing_facts": [],
    "processing_location": {
      "required": "local_only",
      "attested": null
    },
    "budget": {
      "cap": 20.0,
      "currency": "THB",
      "spent": 0.0,
      "source": "platform_trial"
    },
    "approver": {
      "publish": "usr_SYN_mali"
    },
    "handoff": {
      "staff_owner": "svc_mint_SYN"
    },
    "state": "revoked",
    "revocation_source": "channel_unbound",
    "model_calls": [
      {
        "request_id": "req_SYN_08_1",
        "idoris_record_id": null,
        "attempt": 1,
        "version": 1,
        "model": "mdl_SYN_bilingual",
        "status": "in_flight",
        "served_by": "loopback",
        "may_have_executed": true,
        "usage": {
          "tokens": null,
          "source": "pending"
        },
        "cost": {
          "amount": null,
          "source": "pending"
        }
      }
    ],
    "audit": [
      {
        "at": "2026-12-14T09:00:00+07:00",
        "event": "received",
        "actor": "svc_task_SYN_A",
        "to": "awaiting_input",
        "version": 1,
        "note": "已核对商户、品牌版本和 LINE 规格。岗位负责跟进。"
      },
      {
        "at": "2026-12-14T09:05:00+07:00",
        "event": "requested_date",
        "actor": "svc_mint_SYN",
        "to": "awaiting_input",
        "version": 1,
        "note": "向店主追问活动日期。"
      },
      {
        "at": "2026-12-14T09:10:00+07:00",
        "event": "date_provided",
        "actor": "bridge_SYN_line",
        "to": "drafting",
        "version": 1,
        "note": "店主补齐活动日期 2026-12-19。"
      },
      {
        "at": "2026-12-14T09:15:00+07:00",
        "event": "revoked",
        "actor": "svc_task_SYN_A",
        "to": "revoked",
        "version": 1,
        "follow_up_stopped": true,
        "note": "渠道已解绑。冻结在途请求，停调度并收回工具和模型权限，保留岗位交接记录。"
      }
    ]
  }
];


// ---- 以下不是任务单数据，比对脚本不检查 ----
// W1_ROLE：岗位卡上任务单 v0.1 没有字段承载的说明文字。
// 来源：docs/E-STAFF.md「例子与验收」、docs/W1-PLAN.md 第 4 节、docs/products/Agent24.md「建议每个模块记录」、
// contracts/task/STATE-MACHINE.md「推进和审批」「幂等、计量与撤销」第 6 条。属设计口径，未验证。
var W1_ROLE = {
  role_name: "Mint（平面设计实习生）",
  deliverable: "海报初稿：版面图加三组中泰文案和待核项",
  done_condition: "日期补齐，资料版本有效，预算内，审批人批准指定版本和指定用途",
  disable_rule: "停用或撤销时停止定时跟进，撤回工具和模型权限，逐条标记在途调用是否可能已执行，保留可核对的交接记录"
};

// W1_LABELS：枚举值的中文显示名，仅用于界面。
var W1_LABELS = {
  state: {
    awaiting_input: "待补充", drafting: "起草中", awaiting_approval: "待审批",
    approved: "已批准", rejected: "已拒绝", revoked: "已撤销"
  },
  mode: { assistant: "交给现有设计师推进", staff: "岗位自己跟进" },
  purpose: { line_weekend_enrollment: "LINE 周末招生", in_store_weekend_enrollment: "店内周末招生" },
  reason_code: {
    cross_organization: "跨组织请求", knowledge_withdrawn: "资料已撤回", knowledge_conflict: "资料冲突",
    knowledge_expired: "资料复核过期", budget_exceeded: "超出预算", remote_unauthorized: "远程处理未授权",
    command_forbidden: "越权命令"
  },
  revocation_source: {
    member_revoked: "成员被撤权", role_revoked: "岗位被撤权", channel_unbound: "渠道已解绑", admin_cancelled: "管理员取消任务"
  },
  image: { pending: "未出图", draft: "版面草图", not_available: "无图像能力" }
};
